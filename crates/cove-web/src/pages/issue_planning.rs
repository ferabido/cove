//! The planning parts of the issue pages (E10.17 to E10.19): the sidebar sections of dependencies and time
//! tracking on the page of an issue, the forms behind them, and the bulk form of the issue list.
//!
//! | Route | What |
//! |---|---|
//! | `POST /{owner}/{repo}/issues/{number}/dependencies` | add or remove a blocker or a blocked issue |
//! | `POST /{owner}/{repo}/issues/{number}/time` | stopwatch, manual time, estimate, delete an entry |
//! | `POST /{owner}/{repo}/issues/bulk` | one change for the issues ticked in the list |
//!
//! Every form works without JavaScript. Who may do what is decided by the services; the page shows the
//! controls the services say the viewer may use (`can_track`, the repository header's `can_write`).

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::post;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{
    self, AddTime, BulkChange, DependencyChange, DependencyIssue, IssueRef, IssueState, LabelRef,
    MilestoneRef, Relation, StateReason,
};
use cove_core::projects::{self, AddCard, CardRef, ProjectScope, Slot};
use cove_core::repos::RepoRef;
use cove_core::users::UserRef;
use cove_core::{Ctx, Error, PageRequest, TimeEntryId};

use super::issue_page::{Form, Loc, finish, parse_number};
use super::repo_header::RepoHeader;
use crate::i18n;

/// The most time entries the sidebar lists.
const ENTRIES_SHOWN: u32 = 10;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/issues/{number}/dependencies", post(dependencies))
        .route("/{owner}/{repo}/issues/{number}/time", post(time))
        .route("/{owner}/{repo}/issues/{number}/project", post(project))
        .route("/{owner}/{repo}/issues/bulk", post(bulk))
}

// ---------------------------------------------------------------------------------------------------
// Durations

/// `3600` as `1h`, `5400` as `1h 30m`, `45` as `45s`; `0` as `0m`.
pub(crate) fn format_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (hours, minutes, rest) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    let mut parts = Vec::new();
    if hours > 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes > 0 {
        parts.push(format!("{minutes}m"));
    }
    if rest > 0 && hours == 0 {
        parts.push(format!("{rest}s"));
    }
    if parts.is_empty() {
        "0m".to_owned()
    } else {
        parts.join(" ")
    }
}

/// The seconds of a text such as `1h 30m`, `90m`, `2d` (a day is 8 hours), `1w` (5 days), `45s`; a plain
/// number counts minutes. `None` for anything else.
pub(crate) fn parse_duration(text: &str) -> Option<i64> {
    let text = text.trim().to_lowercase();
    if text.is_empty() {
        return None;
    }
    if let Ok(minutes) = text.parse::<i64>() {
        return minutes.checked_mul(60);
    }
    let mut total: i64 = 0;
    let mut number = String::new();
    let mut seen = false;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            number.push(ch);
        } else if ch.is_whitespace() {
            continue;
        } else {
            let unit: i64 = match ch {
                'w' => 5 * 8 * 3600,
                'd' => 8 * 3600,
                'h' => 3600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
            let value: i64 = number.parse().ok()?;
            total = total.checked_add(value.checked_mul(unit)?)?;
            number.clear();
            seen = true;
        }
    }
    (number.is_empty() && seen).then_some(total)
}

// ---------------------------------------------------------------------------------------------------
// The sidebar

/// An issue in the dependencies list.
pub(crate) struct DependencyLink {
    pub(crate) label: String,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) open: bool,
    /// What the remove form posts: `owner/repo#number`.
    pub(crate) reference: String,
}

/// An entry of tracked time.
pub(crate) struct EntryLine {
    pub(crate) id: i64,
    pub(crate) user: String,
    pub(crate) duration: String,
    pub(crate) when: String,
    pub(crate) can_delete: bool,
}

/// The time of an issue as the sidebar shows it.
pub(crate) struct TimeBlock {
    pub(crate) can_track: bool,
    pub(crate) can_estimate: bool,
    pub(crate) enabled: bool,
    pub(crate) estimate: Option<String>,
    pub(crate) spent: String,
    pub(crate) running: Option<String>,
    pub(crate) entries: Vec<EntryLine>,
    pub(crate) by_user: Vec<(String, String)>,
}

/// A project the issue is on.
pub(crate) struct ProjectLine {
    pub(crate) id: i64,
    pub(crate) title: String,
    pub(crate) column: String,
    /// The board page.
    pub(crate) url: String,
}

/// A project the issue could be put on.
pub(crate) struct ProjectChoice {
    pub(crate) id: i64,
    pub(crate) title: String,
}

/// What the page of an issue shows for dependencies and time.
pub(crate) struct Sidebar {
    pub(crate) blocked_by: Vec<DependencyLink>,
    pub(crate) blocks: Vec<DependencyLink>,
    pub(crate) hidden_blocked_by: i64,
    pub(crate) hidden_blocks: i64,
    pub(crate) can_link: bool,
    pub(crate) time: Option<TimeBlock>,
    /// The projects the issue is on (E21.4).
    pub(crate) projects: Vec<ProjectLine>,
    /// Projects it can be added to; empty unless the viewer may organize.
    pub(crate) project_choices: Vec<ProjectChoice>,
}

fn link(header: &RepoHeader, issue: DependencyIssue) -> DependencyLink {
    let same = issue.owner == header.owner && issue.repository == header.name;
    let reference = format!("{}/{}#{}", issue.owner, issue.repository, issue.number);
    DependencyLink {
        label: if same {
            format!("#{}", issue.number)
        } else {
            reference.clone()
        },
        title: issue.title,
        url: format!("/{}/{}/issues/{}", issue.owner, issue.repository, issue.number),
        open: issue.state == IssueState::Open,
        reference,
    }
}

/// The sidebar sections of the issue page for `viewer`. A part that cannot be read stays empty.
pub(crate) async fn sidebar(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    issue: &IssueRef,
    can_organize: bool,
) -> Sidebar {
    let actor = viewer.actor();
    let deps = issues::list_dependencies(ctx, actor, issue.clone()).await.ok();
    let (blocked_by, blocks, hidden_blocked_by, hidden_blocks) = match deps {
        Some(deps) => (
            deps.blocked_by.into_iter().map(|i| link(header, i)).collect(),
            deps.blocks.into_iter().map(|i| link(header, i)).collect(),
            i64::try_from(deps.hidden_blocked_by).unwrap_or(i64::MAX),
            i64::try_from(deps.hidden_blocks).unwrap_or(i64::MAX),
        ),
        None => (Vec::new(), Vec::new(), 0, 0),
    };
    let me = viewer.user_id();
    let mut time = None;
    if let Ok(summary) = issues::get_time_summary(ctx, actor, issue.clone()).await {
        let entries = if summary.entries == 0 {
            Vec::new()
        } else {
            issues::list_time(
                ctx,
                actor,
                issue.clone(),
                PageRequest::first().with_limit(ENTRIES_SHOWN),
            )
            .await
            .map(|page| page.items)
            .unwrap_or_default()
        };
        let ghost = i18n::t("issues.ghost").into_owned();
        time = Some(TimeBlock {
            can_track: summary.can_track,
            can_estimate: can_organize && summary.enabled,
            enabled: summary.enabled,
            estimate: (summary.estimate_seconds > 0).then(|| format_duration(summary.estimate_seconds)),
            spent: format_duration(summary.spent_seconds),
            running: summary
                .running_since
                .map(|at| i18n::ago(at.as_unix_millis() / 1000)),
            entries: entries
                .into_iter()
                .map(|entry| EntryLine {
                    id: entry.id.get(),
                    can_delete: me.is_some() && entry.user.as_ref().map(|u| u.id) == me,
                    user: entry.user.map_or_else(|| ghost.clone(), |user| user.name),
                    duration: format_duration(entry.seconds),
                    when: i18n::ago(entry.created_at.as_unix_millis() / 1000),
                })
                .collect(),
            by_user: summary
                .by_user
                .into_iter()
                .map(|item| {
                    (
                        item.user.map_or_else(|| ghost.clone(), |user| user.name),
                        format_duration(item.seconds),
                    )
                })
                .collect(),
        });
        // Nothing to show when tracking is off and nothing was ever tracked.
        if !summary.enabled && summary.spent_seconds == 0 && summary.estimate_seconds == 0 {
            time = None;
        }
    }
    let on: Vec<ProjectLine> = cove_core::projects::issue_projects(ctx, actor, issue.clone())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|project| ProjectLine {
            url: match (&project.scope, &project.repository) {
                (ProjectScope::Repository, Some(repo)) => {
                    format!(
                        "/{}/{}/projects/{}",
                        project.owner_name,
                        repo.name,
                        project.project.get()
                    )
                }
                (ProjectScope::Organization, _) => {
                    format!("/org/{}/projects/{}", project.owner_name, project.project.get())
                }
                _ => format!("/{}/-/projects/{}", project.owner_name, project.project.get()),
            },
            id: project.project.get(),
            title: project.title,
            column: project.column_title,
        })
        .collect();
    let project_choices = if can_organize {
        cove_core::projects::list_candidate_projects(ctx, actor, issue.clone())
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|project| {
                project.state == IssueState::Open && !on.iter().any(|line| line.id == project.id.get())
            })
            .map(|project| ProjectChoice {
                id: project.id.get(),
                title: project.title,
            })
            .collect()
    } else {
        Vec::new()
    };
    Sidebar {
        projects: on,
        project_choices,
        blocked_by,
        blocks,
        hidden_blocked_by,
        hidden_blocks,
        can_link: can_organize,
        time,
    }
}

// ---------------------------------------------------------------------------------------------------
// Forms

/// What every form handler starts with: the number, the parsed form, the page's path.
fn prepare(number: &str, body: &Bytes, owner: &str, name: &str) -> Result<(i64, Form, String), Response> {
    let Some(number) = parse_number(number) else {
        return Err(StatusCode::NOT_FOUND.into_response());
    };
    let Some(form) = Form::parse(body) else {
        return Err(StatusCode::BAD_REQUEST.into_response());
    };
    Ok((number, form, format!("/{owner}/{name}/issues/{number}")))
}

/// `#12`, `12` or `owner/repo#12` as an issue; the repository of `here` when none is named.
fn parse_issue(text: &str, here: &RepoRef) -> Option<IssueRef> {
    let text = text.trim();
    let (repo, number) = match text.rsplit_once('#') {
        Some((repo, number)) => (repo.trim(), number),
        None => ("", text),
    };
    let number = parse_number(number.trim())?;
    if repo.is_empty() {
        return Some(IssueRef::new(here.clone(), number));
    }
    let (owner, name) = repo.split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .then(|| IssueRef::new(RepoRef::name(owner, name), number))
}

async fn dependencies(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = match prepare(&number, &body, &owner, &name) {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };
    let here = RepoRef::name(owner.clone(), name.clone());
    let result = match parse_issue(form.get("other"), &here) {
        None => Err(Error::invalid("other", cove_core::codes::INVALID)),
        Some(other) => {
            let change = DependencyChange {
                issue: IssueRef::new(here, number),
                relation: if form.get("side") == "blocks" {
                    Relation::Blocks
                } else {
                    Relation::BlockedBy
                },
                other,
            };
            if form.get("action") == "remove" {
                issues::remove_dependency(&ctx, user.actor(), change).await
            } else {
                issues::add_dependency(&ctx, user.actor(), change).await
            }
            .map(|_| Some("side-dependencies".to_owned()))
        }
    };
    finish(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result,
        None,
    )
    .await
}

/// Put the issue on a project's board, or take it off.
async fn project(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = match prepare(&number, &body, &owner, &name) {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };
    let issue = IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number);
    let actor = user.actor();
    let result = match form.get("project").parse::<i64>() {
        Err(_) => Err(Error::invalid("project", cove_core::codes::INVALID)),
        Ok(id) => {
            let id = cove_core::ProjectId::new(id);
            if form.get("action") == "remove" {
                projects::remove_card(&ctx, actor, id, CardRef::Issue(issue)).await
            } else {
                projects::add_card(
                    &ctx,
                    actor,
                    AddCard {
                        project: id,
                        issue,
                        column: None,
                        slot: Slot::Bottom,
                    },
                )
                .await
                .map(|_| ())
            }
        }
    }
    .map(|()| Some("side-projects".to_owned()));
    finish(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result,
        None,
    )
    .await
}

async fn time(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = match prepare(&number, &body, &owner, &name) {
        Ok(prepared) => prepared,
        Err(response) => return response,
    };
    let issue = IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number);
    let actor = user.actor();
    let duration = || {
        parse_duration(form.get("duration"))
            .ok_or_else(|| Error::invalid("duration", cove_core::codes::INVALID))
    };
    let result = match form.get("action") {
        "start" => issues::start_stopwatch(&ctx, actor, issue).await.map(|_| ()),
        "stop" => issues::stop_stopwatch(&ctx, actor, issue).await.map(|_| ()),
        "cancel" => issues::cancel_stopwatch(&ctx, actor, issue).await,
        "add" => match duration() {
            Ok(seconds) => issues::add_time(&ctx, actor, AddTime { issue, seconds })
                .await
                .map(|_| ()),
            Err(error) => Err(error),
        },
        "estimate" => {
            // An empty field removes the estimate.
            let seconds = if form.get("duration").trim().is_empty() {
                Ok(0)
            } else {
                duration()
            };
            match seconds {
                Ok(seconds) => issues::set_estimate(&ctx, actor, issue, seconds)
                    .await
                    .map(|_| ()),
                Err(error) => Err(error),
            }
        }
        "delete" => match form.get("entry").parse::<i64>() {
            Ok(entry) => issues::delete_time(&ctx, actor, issue, TimeEntryId::new(entry)).await,
            Err(_) => Err(Error::NotFound),
        },
        _ => Err(Error::invalid("action", cove_core::codes::INVALID)),
    }
    .map(|()| Some("side-time".to_owned()));
    finish(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result,
        None,
    )
    .await
}

// ---------------------------------------------------------------------------------------------------
// Bulk

/// The query that carries the result of a bulk change back to the list: `bulk_ok` and `bulk_failed`
/// (`number.code,...`).
const BULK_OK: &str = "bulk_ok";
const BULK_FAILED: &str = "bulk_failed";

async fn bulk(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let base = format!("/{owner}/{name}/issues");
    let Ok(pairs) = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let field = |key: &str| pairs.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.trim());
    let here = RepoRef::name(owner.clone(), name.clone());
    let numbers: Vec<i64> = pairs
        .iter()
        .filter(|(k, _)| k == "number")
        .filter_map(|(_, v)| parse_number(v))
        .collect();
    let back = |query: Vec<(&str, String)>| {
        let mut url = if field("state") == "closed" {
            format!("{base}?state=closed")
        } else {
            base.clone()
        };
        let encoded = serde_urlencoded::to_string(&query).unwrap_or_default();
        url.push(if url.contains('?') { '&' } else { '?' });
        url.push_str(&encoded);
        Redirect::to(&url).into_response()
    };
    if numbers.is_empty() {
        return back(vec![(BULK_FAILED, "none".to_owned())]);
    }
    let mut change = BulkChange {
        issues: numbers.iter().map(|n| IssueRef::new(here.clone(), *n)).collect(),
        add_labels: Vec::new(),
        remove_labels: Vec::new(),
        add_assignees: Vec::new(),
        remove_assignees: Vec::new(),
        milestone: None,
        clear_milestone: false,
        add_to_project: None,
        remove_from_project: None,
        state: None,
        state_reason: None,
    };
    match field("op") {
        "add_label" => change.add_labels.push(LabelRef::Name(field("label").to_owned())),
        "remove_label" => change
            .remove_labels
            .push(LabelRef::Name(field("label").to_owned())),
        "set_milestone" => change.milestone = Some(MilestoneRef::Title(field("milestone").to_owned())),
        "clear_milestone" => change.clear_milestone = true,
        "add_to_project" | "remove_from_project" => match field("project").parse::<i64>() {
            Ok(id) if field("op") == "add_to_project" => {
                change.add_to_project = Some(cove_core::ProjectId::new(id));
            }
            Ok(id) => change.remove_from_project = Some(cove_core::ProjectId::new(id)),
            Err(_) => return back(vec![(BULK_FAILED, "none".to_owned())]),
        },
        "assign" => change.add_assignees.push(UserRef::Name(field("user").to_owned())),
        "unassign" => change
            .remove_assignees
            .push(UserRef::Name(field("user").to_owned())),
        "close" => {
            change.state = Some(IssueState::Closed);
            change.state_reason = Some(match field("reason") {
                "not_planned" => StateReason::NotPlanned,
                "duplicate" => StateReason::Duplicate,
                _ => StateReason::Completed,
            });
        }
        "reopen" => change.state = Some(IssueState::Open),
        _ => return back(vec![(BULK_FAILED, "none".to_owned())]),
    }
    match issues::bulk_update_issues(&ctx, user.actor(), change).await {
        Ok(result) => {
            let failed: Vec<String> = result
                .outcomes
                .iter()
                .filter_map(|outcome| {
                    outcome.failure.as_ref().map(|failure| {
                        let code = match &failure.error {
                            Error::Conflict { code } => (*code).to_owned(),
                            Error::Invalid { fields } if fields.len() == 1 => fields[0].code.to_owned(),
                            other => other.code().to_owned(),
                        };
                        format!("{}.{code}", outcome.issue.number)
                    })
                })
                .collect();
            let mut query = vec![(BULK_OK, result.applied().to_string())];
            if !failed.is_empty() {
                query.push((BULK_FAILED, failed.join(",")));
            }
            back(query)
        }
        Err(Error::Unauthenticated) => Redirect::to(&super::shell::sign_in_url(&base)).into_response(),
        Err(error) => {
            let code = match &error {
                Error::Invalid { fields } if fields.len() == 1 => fields[0].code.to_owned(),
                other => other.code().to_owned(),
            };
            tracing::debug!(%error, "a bulk change was refused");
            back(vec![(BULK_FAILED, format!("all.{code}"))])
        }
    }
}

/// The notice the list shows after a bulk change, from its query string; `None` when there is none.
pub(crate) fn bulk_notice(pairs: &[(String, String)]) -> Option<(bool, String)> {
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let applied: Option<usize> = get(BULK_OK).and_then(|v| v.parse().ok());
    let failed = get(BULK_FAILED);
    if applied.is_none() && failed.is_none() {
        return None;
    }
    let mut text = match applied {
        Some(count) => i18n::tn("issues.bulk_done", i64::try_from(count).unwrap_or(0)),
        None => String::new(),
    };
    if let Some(failed) = failed {
        if failed == "none" {
            return Some((false, i18n::t("issues.bulk_none").into_owned()));
        }
        let mut lines = Vec::new();
        for item in failed.split(',').take(100) {
            let Some((number, code)) = item.split_once('.') else {
                continue;
            };
            let reason = i18n::error_text(i18n::current(), code);
            lines.push(if number == "all" {
                reason
            } else {
                format!("#{number}: {reason}")
            });
        }
        if !lines.is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&i18n::t("issues.bulk_failed"));
            text.push(' ');
            text.push_str(&lines.join("; "));
        }
        return Some((false, text));
    }
    Some((true, text))
}
