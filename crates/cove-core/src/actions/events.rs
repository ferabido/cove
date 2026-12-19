//! The triggers beyond push and pull request (E22.10): `workflow_dispatch` with inputs, `schedule`, and the
//! activities of `release`, `issues`, `issue_comment`, `pull_request_review`, `create`, `delete` and `fork`.
//!
//! Where a run happens: `create` runs at the new reference, `release` at the tag, `pull_request_review` at
//! the head of the pull request, all others at the head of the default branch (as in Gitea: the workflow
//! files come from the default branch for events that have no commit of their own). A schedule is read from
//! the default branch and refreshed when it moves.

use std::collections::BTreeMap;

use cove_store::Timestamp;
use cove_store::ids::RepoId;
use serde_json::{Value, json};

use super::contexts::{EventFacts, RepoFacts};
use super::runs::{self, Start};
use super::workflow::Workflow;
use super::workflow::cron::Cron;
use crate::actor::{Actor, ActorRef};
use crate::code;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::events::Event;
use crate::repos::RepoRef;

/// The name of the scheduled job that starts the runs of `schedule` triggers.
pub const SCHEDULE_JOB: &str = "actions.schedule";

/// A schedule that is later than this when the job sees it (the instance was down) is not run, only moved on.
const SCHEDULE_GRACE_MS: i64 = 10 * 60 * 1000;

/// What an event is, for the workflows.
struct Occurrence {
    name: &'static str,
    action: Option<String>,
    extra: Value,
    /// The reference and commit; `None`: the default branch.
    at: Option<(String, String)>,
    need_approval: bool,
}

impl Occurrence {
    fn new(name: &'static str, action: &str, extra: Value) -> Self {
        Self {
            name,
            action: (!action.is_empty()).then(|| action.to_owned()),
            extra,
            at: None,
            need_approval: false,
        }
    }
}

/// The reference and head commit of the default branch.
async fn default_head(ctx: &Ctx, repository: RepoId, facts: &RepoFacts) -> Option<(String, String)> {
    let resolved = code::resolve_revision(
        ctx,
        &Actor::System,
        RepoRef::Id(repository),
        Some(&facts.default_branch),
    )
    .await
    .ok()?;
    Some((format!("refs/heads/{}", facts.default_branch), resolved.commit))
}

async fn fire(
    ctx: &Ctx,
    repository: RepoId,
    by: ActorRef,
    occurrence: Occurrence,
    only_file: Option<String>,
    inputs: Value,
) -> Result<Vec<i64>, Error> {
    let repo = runs::repo_facts(ctx, repository).await?;
    let Some((git_ref, sha)) = (match occurrence.at.clone() {
        Some(at) => Some(at),
        None => default_head(ctx, repository, &repo).await,
    }) else {
        return Ok(Vec::new());
    };
    let (user, actor) = runs::actor_name(ctx, by).await;
    let message = runs::commit_message(ctx, repository, &sha).await;
    let event = EventFacts {
        name: occurrence.name.to_owned(),
        git_ref,
        sha,
        before: None,
        base_ref: String::new(),
        head_ref: String::new(),
        action: occurrence.action,
        pull_number: None,
        pull_title: String::new(),
        actor,
        commit_message: message,
        extra: occurrence.extra,
        inputs,
    };
    let (numbers, problems) = runs::start_runs(
        ctx,
        Start {
            repo,
            repository,
            event,
            trigger_user: user,
            need_approval: occurrence.need_approval,
            changed: None,
            compare_base: None,
            only_file,
        },
    )
    .await?;
    for problem in problems {
        tracing::info!(%repository, path = %problem.path, reason = %problem.message, "a workflow cannot be used");
    }
    Ok(numbers)
}

fn user_json(name: Option<&str>) -> Value {
    let name = name.unwrap_or("ghost");
    json!({"login": name, "username": name})
}

async fn issue_json(ctx: &Ctx, issue: cove_store::ids::IssueId) -> Option<(Value, bool)> {
    let row = cove_store::issues::get_by_id(ctx.store().reader(), issue)
        .await
        .ok()??;
    let is_pull = row.kind == "pull_request";
    let mut value = json!({
        "number": row.number,
        "title": row.title,
        "body": row.body,
        "state": if row.is_closed { "closed" } else { "open" },
        "user": user_json(row.author_name.as_deref()),
    });
    if is_pull {
        value["pull_request"] = json!({});
    }
    Some((value, is_pull))
}

/// Starts the workflows the event triggers. Called by the run tracker for every event; most are ignored.
pub async fn on_event(ctx: &Ctx, event: &Event, by: ActorRef) -> Result<(), Error> {
    match event {
        Event::IssueOpened(change) => issue_event(ctx, change.issue, change.repository, "opened", by).await?,
        Event::IssueReopened(change) => {
            issue_event(ctx, change.issue, change.repository, "reopened", by).await?;
        }
        Event::IssueClosed(closed) => {
            issue_event(ctx, closed.issue.issue, closed.issue.repository, "closed", by).await?;
        }
        Event::IssueLabelAdded(label) => labelled(ctx, label, "labeled", by).await?,
        Event::IssueLabelRemoved(label) => labelled(ctx, label, "unlabeled", by).await?,
        Event::IssueCommentCreated(change) => {
            let Some((issue, _)) = issue_json(ctx, change.issue.issue).await else {
                return Ok(());
            };
            let comment = cove_store::actions::schedules::comment_body(ctx.store().reader(), change.comment)
                .await?
                .unwrap_or_default();
            let author = match comment.1 {
                Some(id) => cove_store::users::get(ctx.store().reader(), id)
                    .await?
                    .map(|u| u.name),
                None => None,
            };
            let extra = json!({
                "issue": issue,
                "comment": {"id": change.comment.get(), "body": comment.0, "user": user_json(author.as_deref())},
            });
            fire(
                ctx,
                change.issue.repository,
                by,
                Occurrence::new("issue_comment", "created", extra),
                None,
                Value::Null,
            )
            .await?;
        }
        Event::PullReviewSubmitted(review) => {
            let Some(pull) = cove_store::pulls::get(ctx.store().reader(), review.issue.issue).await? else {
                return Ok(());
            };
            let Some((issue, _)) = issue_json(ctx, review.issue.issue).await else {
                return Ok(());
            };
            let author = cove_store::issues::get_by_id(ctx.store().reader(), review.issue.issue)
                .await?
                .and_then(|i| i.author_id);
            let mut occurrence = Occurrence::new(
                "pull_request_review",
                "submitted",
                json!({
                    "pull_request": {
                        "number": review.issue.number,
                        "title": issue["title"],
                        "head": {"ref": pull.head_branch, "sha": pull.head_commit},
                        "base": {"ref": pull.base_branch},
                    },
                    "review": {"state": review.state, "id": review.review.get()},
                }),
            );
            occurrence.at = Some((
                format!("refs/pull/{}/head", review.issue.number),
                pull.head_commit.clone(),
            ));
            occurrence.need_approval =
                pull.is_cross_repository() && !runs::may_write(ctx, review.issue.repository, author).await;
            fire(ctx, review.issue.repository, by, occurrence, None, Value::Null).await?;
        }
        Event::ReleasePublished(release) => {
            if release.draft {
                return Ok(());
            }
            let repo = runs::repo_facts(ctx, release.repository).await?;
            let resolved = code::resolve_revision(
                ctx,
                &Actor::System,
                RepoRef::Id(release.repository),
                Some(&format!("refs/tags/{}", release.tag)),
            )
            .await;
            let Ok(resolved) = resolved else {
                return Ok(());
            };
            let mut occurrence = Occurrence::new(
                "release",
                "published",
                json!({"release": {
                    "tag_name": release.tag,
                    "draft": release.draft,
                    "prerelease": release.prerelease,
                    "html_url": format!("{}/{}/releases/tag/{}", ctx.base_url(), repo.full_name(), release.tag),
                }}),
            );
            occurrence.at = Some((format!("refs/tags/{}", release.tag), resolved.commit));
            fire(ctx, release.repository, by, occurrence, None, Value::Null).await?;
        }
        Event::RepositoryForked(forked) => {
            let child = runs::repo_facts(ctx, forked.repository).await?;
            let extra = json!({"forkee": {
                "full_name": child.full_name(),
                "name": child.name,
                "owner": {"login": child.owner},
            }});
            fire(
                ctx,
                forked.parent,
                by,
                Occurrence::new("fork", "", extra),
                None,
                Value::Null,
            )
            .await?;
        }
        Event::RepositoryPushed(pushed) => {
            for update in &pushed.refs {
                let (kind, short) = if let Some(b) = update.name.strip_prefix("refs/heads/") {
                    ("branch", b)
                } else if let Some(t) = update.name.strip_prefix("refs/tags/") {
                    ("tag", t)
                } else {
                    continue;
                };
                let extra = json!({"ref": short, "ref_type": kind});
                match (&update.old, &update.new) {
                    (None, Some(new)) => {
                        let mut occurrence = Occurrence::new("create", "", extra);
                        occurrence.at = Some((update.name.clone(), new.clone()));
                        fire(ctx, pushed.repository, by, occurrence, None, Value::Null).await?;
                    }
                    (Some(_), None) => {
                        fire(
                            ctx,
                            pushed.repository,
                            by,
                            Occurrence::new("delete", "", extra),
                            None,
                            Value::Null,
                        )
                        .await?;
                    }
                    _ => {}
                }
                let repo = runs::repo_facts(ctx, pushed.repository).await?;
                if update.new.is_some() && short == repo.default_branch && kind == "branch" {
                    refresh_schedules(ctx, pushed.repository).await?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

async fn issue_event(
    ctx: &Ctx,
    issue: cove_store::ids::IssueId,
    repository: RepoId,
    action: &str,
    by: ActorRef,
) -> Result<(), Error> {
    let Some((value, is_pull)) = issue_json(ctx, issue).await else {
        return Ok(());
    };
    if is_pull {
        return Ok(());
    }
    fire(
        ctx,
        repository,
        by,
        Occurrence::new("issues", action, json!({"issue": value})),
        None,
        Value::Null,
    )
    .await?;
    Ok(())
}

async fn labelled(
    ctx: &Ctx,
    change: &crate::events::IssueLabelChange,
    action: &str,
    by: ActorRef,
) -> Result<(), Error> {
    let Some((value, is_pull)) = issue_json(ctx, change.issue.issue).await else {
        return Ok(());
    };
    if is_pull {
        return Ok(());
    }
    let name = if change.organization {
        let owner = cove_store::repos::get(ctx.store().reader(), change.issue.repository)
            .await?
            .map(|r| r.owner_id);
        match owner {
            Some(owner) => cove_store::org_labels::get(ctx.store().reader(), owner, change.label)
                .await?
                .map(|l| l.name),
            None => None,
        }
    } else {
        cove_store::labels::get(ctx.store().reader(), change.issue.repository, change.label)
            .await?
            .map(|l| l.name)
    };
    fire(
        ctx,
        change.issue.repository,
        by,
        Occurrence::new(
            "issues",
            action,
            json!({"issue": value, "label": {"name": name.unwrap_or_default()}}),
        ),
        None,
        Value::Null,
    )
    .await?;
    Ok(())
}

// ---- workflow_dispatch ----

/// A request to start a workflow by hand.
#[derive(Clone, Debug, Default)]
pub struct DispatchWorkflow {
    /// The workflow file: its name (`ci.yml`) or path (`.gitea/workflows/ci.yml`).
    pub workflow: String,
    /// The branch or tag to run at; the default branch when absent.
    pub git_ref: Option<String>,
    /// The inputs, by name.
    pub inputs: BTreeMap<String, String>,
}

/// Starts a workflow that has a `workflow_dispatch` trigger. Returns the number of the run.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (write access to the code is needed); `Invalid` on
/// `workflow` (`not_found`, `not_dispatchable`, `invalid`), `ref` (`unknown`, `invalid`) and `inputs.<name>`
/// (`required`, `unknown`, `invalid`, `invalid_choice`); `Conflict` `disabled` when Actions are off, `Invalid` `workflow` `disabled` for a workflow that is switched off.
pub async fn dispatch_workflow(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    request: DispatchWorkflow,
) -> Result<i64, Error> {
    let repository = runs::authorize_write(ctx, actor, &repo).await?;
    if !super::admin::is_enabled(ctx, repository).await? {
        return Err(Error::conflict(crate::error::codes::DISABLED));
    }
    let facts = runs::repo_facts(ctx, repository).await?;
    let wanted = request
        .git_ref
        .clone()
        .unwrap_or_else(|| facts.default_branch.clone());
    let resolved = code::resolve_revision(ctx, &Actor::System, RepoRef::Id(repository), Some(&wanted))
        .await
        .map_err(|e| match e {
            Error::Invalid { .. } | Error::NotFound => Error::invalid("ref", "unknown"),
            other => other,
        })?;
    let git_ref = match resolved.ref_name {
        Some(name) if name.starts_with("refs/heads/") || name.starts_with("refs/tags/") => name,
        _ => return Err(Error::invalid("ref", "invalid")),
    };
    let files = super::discover::read_workflow_files(ctx, repository, &resolved.commit).await?;
    let file = files
        .iter()
        .find(|f| f.path == request.workflow || f.path.rsplit('/').next() == Some(request.workflow.as_str()))
        .ok_or_else(|| Error::invalid("workflow", "not_found"))?;
    if super::admin::disabled_files(ctx, repository)
        .await?
        .contains(&file.path)
    {
        return Err(Error::invalid("workflow", crate::error::codes::DISABLED));
    }
    let workflow =
        Workflow::parse(&file.path, &file.content).map_err(|_| Error::invalid("workflow", "invalid"))?;
    let trigger = workflow
        .dispatch_trigger()
        .ok_or_else(|| Error::invalid("workflow", "not_dispatchable"))?;
    let inputs = trigger
        .resolve_inputs(&request.inputs)
        .map_err(|(name, code)| Error::invalid(format!("inputs.{name}"), code))?;
    let numbers = fire_at(
        ctx,
        repository,
        actor.reference(),
        git_ref,
        resolved.commit,
        file.path.clone(),
        inputs,
    )
    .await?;
    numbers
        .first()
        .copied()
        .ok_or_else(|| Error::invalid("workflow", "invalid"))
}

async fn fire_at(
    ctx: &Ctx,
    repository: RepoId,
    by: ActorRef,
    git_ref: String,
    sha: String,
    file: String,
    inputs: Value,
) -> Result<Vec<i64>, Error> {
    let mut occurrence = Occurrence::new("workflow_dispatch", "", Value::Null);
    occurrence.at = Some((git_ref, sha));
    fire(ctx, repository, by, occurrence, Some(file), inputs).await
}

// ---- schedule ----

fn unix_seconds(time: Timestamp) -> i64 {
    time.as_unix_millis().div_euclid(1000)
}

/// Reads the cron entries of the workflows of the default branch into the schedule table.
pub async fn refresh_schedules(ctx: &Ctx, repository: RepoId) -> Result<(), Error> {
    let repo = runs::repo_facts(ctx, repository).await?;
    let Some((_, sha)) = default_head(ctx, repository, &repo).await else {
        return Ok(());
    };
    let files = super::discover::read_workflow_files(ctx, repository, &sha).await?;
    let now = ctx.now();
    let mut entries = Vec::new();
    for file in &files {
        if !file.content.contains("schedule") {
            continue;
        }
        let Ok(workflow) = Workflow::parse(&file.path, &file.content) else {
            continue;
        };
        for text in workflow.cron_entries() {
            let Ok(cron) = Cron::parse(&text) else {
                continue;
            };
            if let Some(next) = cron.next_after(unix_seconds(now)) {
                entries.push((file.path.clone(), text, Timestamp::from_unix_millis(next * 1000)));
            }
        }
    }
    let mut tx = ctx.store().write().await?;
    cove_store::actions::schedules::replace(&mut tx, repository, &entries).await?;
    tx.commit().await?;
    Ok(())
}

/// Starts the runs of the schedules that are due and moves each to its next time. Returns how many runs
/// it started.
pub async fn run_due_schedules(ctx: &Ctx) -> Result<u32, Error> {
    let now = ctx.now();
    let due = cove_store::actions::schedules::due(ctx.store().reader(), now, 200).await?;
    let mut started = 0;
    for row in due {
        let next = Cron::parse(&row.cron)
            .ok()
            .and_then(|c| c.next_after(unix_seconds(now)))
            .map_or(
                Timestamp::from_unix_millis(now.as_unix_millis() + 365 * 24 * 3600 * 1000),
                |s| Timestamp::from_unix_millis(s * 1000),
            );
        let mut tx = ctx.store().write().await?;
        cove_store::actions::schedules::set_next(&mut tx, row.id, next).await?;
        tx.commit().await?;
        if now.as_unix_millis() - row.next_run_at.as_unix_millis() > SCHEDULE_GRACE_MS {
            continue;
        }
        let mut occurrence = Occurrence::new("schedule", &row.cron, Value::Null);
        occurrence.action = Some(row.cron.clone());
        match fire(
            ctx,
            row.repository_id,
            ActorRef::System,
            occurrence,
            Some(row.workflow_file.clone()),
            Value::Null,
        )
        .await
        {
            Ok(numbers) => started += numbers.len() as u32,
            Err(error) => {
                tracing::warn!(%error, repository = %row.repository_id, "a scheduled run cannot start")
            }
        }
    }
    Ok(started)
}
