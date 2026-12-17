//! The payloads of webhooks, in the shapes of Gitea's `modules/structs` (`hook.go`, `repo.go`, `issue.go`,
//! `pull.go`, `user.go`, ...; MIT, ported field names and nesting, see THIRD-PARTY-NOTICES.md).
//!
//! A payload is made from a feed entry ([`build`]): the entry says *what* happened, the current state of the
//! repository, issue or pull request is read through the services (as the system actor) for the rest. So a
//! payload shows the state at the time it is cut, which is moments after the event.
//!
//! Deviations from Gitea, all deliberate: e-mail addresses of users are empty (a hook receiver is not
//! entitled to them); `changes.from` of an edited issue is not sent (the previous text is not kept); the
//! `fork` and `wiki` events are not sent (there is no such feature); `package` events are sent for packages linked to a repository, with the package made from the event; the commits of a
//! push carry no lists of changed files (`added`, `removed`, `modified` are empty); `verification` is
//! `null`.

use cove_git::code as git;
use cove_store::feed::FeedRow;
use cove_store::ids::{RepoId, UserId};
use serde_json::{Value, json};

use super::events::HookEvent;
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::issues::{self, IssueKind, IssueRef};
use crate::pulls;
use crate::repos::{self, RepoRef, Repository};

/// The most commits a push payload lists (Gitea's default `[webhook] PAYLOAD_COMMIT_LIMIT` is 5; Gitea's
/// own API shows up to 20 in the feed of a push).
const PUSH_COMMITS_MAX: usize = 20;

/// One payload to send, with the data hooks are matched on.
#[derive(Clone, Debug)]
pub(crate) struct Built {
    /// The event.
    pub(crate) event: HookEvent,
    /// The branch the branch filter is matched against, when the event has one.
    pub(crate) branch: Option<String>,
    /// The JSON payload.
    pub(crate) body: Value,
}

/// Whether events of this feed kind can become a webhook event.
pub(crate) fn may_fire(kind: &str) -> bool {
    matches!(
        kind,
        "repository.created"
            | "repository.updated"
            | "repository.deleted"
            | "repository.pushed"
            | "repository.transferred"
            | "commit_status.changed"
            | "release.published"
            | "release.updated"
            | "release.deleted"
            | "package.created"
            | "package.deleted"
    ) || kind.starts_with("issue.")
        || kind.starts_with("pull_request.")
        || kind.starts_with("pull_review.")
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn number(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64)
}

fn visibility_name<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// A Gitea `User`.
fn user_json(ctx: &Ctx, id: i64, name: &str, display: &str, created: Option<Value>) -> Value {
    let base = ctx.base_url();
    json!({
        "id": id,
        "login": name,
        "login_name": "",
        "source_id": 0,
        "full_name": display,
        "email": "",
        "avatar_url": format!("{base}/-/avatar/{name}"),
        "html_url": format!("{base}/{name}"),
        "language": "",
        "is_admin": false,
        "last_login": "0001-01-01T00:00:00Z",
        "created": created.unwrap_or(Value::Null),
        "restricted": false,
        "active": true,
        "prohibit_login": false,
        "location": "",
        "website": "",
        "description": "",
        "visibility": "public",
        "followers_count": 0,
        "following_count": 0,
        "starred_repos_count": 0,
        "username": name,
    })
}

async fn user_by_id(ctx: &Ctx, id: UserId) -> Option<Value> {
    let row = cove_store::users::get(ctx.store().reader(), id).await.ok()??;
    Some(user_json(
        ctx,
        row.id.get(),
        &row.name,
        &row.display_name,
        serde_json::to_value(row.created_at).ok(),
    ))
}

/// The user that caused an entry: the actor, or a system user.
async fn sender_of(ctx: &Ctx, row: &FeedRow) -> Value {
    if let Some(id) = row.actor_user_id
        && let Some(user) = user_by_id(ctx, id).await
    {
        return user;
    }
    user_json(ctx, 0, row.actor_name.as_deref().unwrap_or("system"), "", None)
}

/// A Gitea `Repository`.
fn repository_json(ctx: &Ctx, repo: &Repository, owner: Value) -> Value {
    let base = ctx.base_url();
    let html = format!("{base}/{}", repo.full_name);
    let private = visibility_name(&repo.visibility) != "public";
    json!({
        "id": repo.id.get(),
        "owner": owner,
        "name": repo.name,
        "full_name": repo.full_name,
        "description": repo.description,
        "empty": repo.empty,
        "private": private,
        "fork": false,
        "template": false,
        "parent": null,
        "mirror": false,
        "size": repo.git_size / 1024,
        "language": "",
        "languages_url": format!("{base}/api/v1/repos/{}/languages", repo.full_name),
        "html_url": html,
        "url": format!("{base}/api/v1/repos/{}", repo.full_name),
        "link": "",
        "ssh_url": repo.clone_urls.ssh,
        "clone_url": repo.clone_urls.http,
        "original_url": "",
        "website": repo.website,
        "stars_count": repo.star_count,
        "forks_count": 0,
        "watchers_count": 0,
        "open_issues_count": 0,
        "open_pr_counter": 0,
        "release_counter": 0,
        "default_branch": repo.default_branch,
        "archived": repo.archived,
        "created_at": repo.created_at,
        "updated_at": repo.updated_at,
        "archived_at": repo.archived_at,
        "permissions": { "admin": false, "push": false, "pull": true },
        "has_issues": true,
        "has_wiki": repo.wiki_enabled,
        "has_pull_requests": repo.pull_requests_enabled,
        "has_projects": false,
        "has_releases": false,
        "has_packages": false,
        "has_actions": false,
        "object_format_name": visibility_name(&repo.object_format),
        "avatar_url": "",
        "internal": visibility_name(&repo.visibility) == "internal",
        "topics": [],
    })
}

/// The repository and its owner for a payload; a repository that is gone is made from the event.
async fn repository_of(ctx: &Ctx, row: &FeedRow, data: &Value) -> Value {
    let id: RepoId = row.repository_id;
    match repos::get_repository(ctx, &Actor::System, RepoRef::Id(id)).await {
        Ok(repo) => {
            let owner = match user_by_id(ctx, repo.owner.id).await {
                Some(user) => user,
                None => user_json(ctx, repo.owner.id.get(), &repo.owner.name, "", None),
            };
            repository_json(ctx, &repo, owner)
        }
        Err(_) => {
            let name = text(data, "name");
            let owner = user_json(ctx, number(data, "owner").unwrap_or(0), &row.owner_name, "", None);
            let base = ctx.base_url();
            let full = format!(
                "{}/{}",
                row.owner_name,
                if name.is_empty() {
                    &row.repository_name
                } else {
                    &name
                }
            );
            json!({
                "id": id.get(),
                "owner": owner,
                "name": if name.is_empty() { row.repository_name.clone() } else { name },
                "full_name": full,
                "html_url": format!("{base}/{full}"),
                "private": true,
            })
        }
    }
}

fn commit_json(ctx: &Ctx, repo_full: &str, c: &git::CommitInfo) -> Value {
    let base = ctx.base_url();
    let when = |p: &git::Person| -> String {
        let secs = p.time.unwrap_or(0);
        cove_store::Timestamp::from_unix_millis(secs.saturating_mul(1000)).to_string()
    };
    let person = |p: &git::Person| json!({ "name": p.name, "email": "", "username": "" });
    json!({
        "id": c.id.to_hex(),
        "tree_id": c.tree.to_hex(),
        "message": c.message,
        "url": format!("{base}/{repo_full}/commit/{}", c.id.to_hex()),
        "author": person(&c.author),
        "committer": person(&c.committer),
        "verification": null,
        "timestamp": when(&c.committer),
        "added": [],
        "removed": [],
        "modified": [],
    })
}

async fn walk_commits(
    ctx: &Ctx,
    repo: RepoId,
    rev: &str,
    exclude: Vec<String>,
) -> Result<Vec<git::CommitInfo>, Error> {
    let page = ctx
        .repos()
        .log(
            repo.get(),
            git::LogQuery {
                rev: rev.to_owned(),
                exclude,
                limit: PUSH_COMMITS_MAX,
                ..git::LogQuery::default()
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "read the commits of a push", e))?;
    Ok(page.items)
}

fn short_ref(name: &str) -> (&str, &'static str) {
    if let Some(branch) = name.strip_prefix("refs/heads/") {
        (branch, "branch")
    } else if let Some(tag) = name.strip_prefix("refs/tags/") {
        (tag, "tag")
    } else {
        (name, "branch")
    }
}

fn full_ref(name: &str) -> String {
    if name.starts_with("refs/") {
        name.to_owned()
    } else {
        format!("refs/heads/{name}")
    }
}

async fn push_events(ctx: &Ctx, row: &FeedRow, data: &Value) -> Result<Vec<Built>, Error> {
    let repository = repository_of(ctx, row, data).await;
    let sender = sender_of(ctx, row).await;
    let full = text(&repository, "full_name");
    let base = ctx.base_url();
    let mut out = Vec::new();
    for entry in data.get("refs").and_then(Value::as_array).into_iter().flatten() {
        let name = full_ref(&text(entry, "name"));
        let (short, ref_type) = short_ref(&name);
        let old = entry.get("old").and_then(Value::as_str).map(str::to_owned);
        let new = entry.get("new").and_then(Value::as_str).map(str::to_owned);
        let branch = (ref_type == "branch").then(|| short.to_owned());
        match (&old, &new) {
            (_, None) => out.push(Built {
                event: HookEvent::Delete,
                branch,
                body: json!({
                    "ref": short,
                    "ref_type": ref_type,
                    "pusher_type": "user",
                    "repository": repository,
                    "sender": sender,
                }),
            }),
            (old, Some(new)) => {
                if old.is_none() {
                    out.push(Built {
                        event: HookEvent::Create,
                        branch: branch.clone(),
                        body: json!({
                            "sha": new,
                            "ref": short,
                            "ref_type": ref_type,
                            "repository": repository,
                            "sender": sender,
                        }),
                    });
                }
                let exclude = old.iter().cloned().collect::<Vec<_>>();
                let commits = walk_commits(ctx, row.repository_id, new, exclude)
                    .await
                    .unwrap_or_default();
                let list: Vec<Value> = commits.iter().map(|c| commit_json(ctx, &full, c)).collect();
                let before = old.clone().unwrap_or_else(|| "0".repeat(new.len()));
                out.push(Built {
                    event: HookEvent::Push,
                    branch,
                    body: json!({
                        "ref": name,
                        "before": before,
                        "after": new,
                        "compare_url": format!("{base}/{full}/compare/{before}...{new}"),
                        "commits": list,
                        "total_commits": commits.len(),
                        "head_commit": list.first().cloned().unwrap_or(Value::Null),
                        "repository": repository,
                        "pusher": sender,
                        "sender": sender,
                    }),
                });
            }
        }
    }
    Ok(out)
}

fn label_json(ctx: &Ctx, repo_full: &str, label: &issues::labels::Label) -> Value {
    json!({
        "id": label.id.get(),
        "name": label.name,
        "exclusive": label.exclusive,
        "is_archived": false,
        "color": label.color.trim_start_matches('#'),
        "description": label.description,
        "url": format!("{}/api/v1/repos/{repo_full}/labels/{}", ctx.base_url(), label.id.get()),
    })
}

fn milestone_json(m: &issues::milestones::Milestone) -> Value {
    json!({
        "id": m.id.get(),
        "title": m.title,
        "description": m.description,
        "state": visibility_name(&m.state),
        "open_issues": m.open_issues,
        "closed_issues": m.closed_issues,
        "created_at": m.created_at,
        "updated_at": m.updated_at,
        "closed_at": m.closed_at,
        "due_on": m.due_at,
    })
}

fn issue_user(ctx: &Ctx, user: &Option<issues::IssueUser>) -> Value {
    match user {
        Some(u) => user_json(ctx, u.id.get(), &u.name, &u.display_name, None),
        None => Value::Null,
    }
}

async fn issue_json(ctx: &Ctx, issue: &issues::Issue, repository: &Value) -> Value {
    let full = text(repository, "full_name");
    let base = ctx.base_url();
    let by = IssueRef::new(RepoRef::Id(issue.repository), issue.number);
    let labels = issues::labels::list_issue_labels(ctx, &Actor::System, by.clone())
        .await
        .unwrap_or_default();
    let assignees = issues::assignees::list_assignees(ctx, &Actor::System, by.clone())
        .await
        .unwrap_or_default();
    let milestone = issues::milestones::issue_milestone(ctx, &Actor::System, by.clone())
        .await
        .ok()
        .flatten();
    let segment = if issue.kind == IssueKind::PullRequest {
        "pulls"
    } else {
        "issues"
    };
    json!({
        "id": issue.id.get(),
        "url": format!("{base}/api/v1/repos/{full}/issues/{}", issue.number),
        "html_url": format!("{base}/{full}/{segment}/{}", issue.number),
        "number": issue.number,
        "user": issue_user(ctx, &issue.author),
        "original_author": "",
        "original_author_id": 0,
        "title": issue.title,
        "body": issue.body,
        "ref": "",
        "labels": labels.iter().map(|l| label_json(ctx, &full, l)).collect::<Vec<_>>(),
        "milestone": milestone.as_ref().map(milestone_json),
        "assignee": assignees.first().map(|u| issue_user(ctx, &Some(u.clone()))),
        "assignees": assignees.iter().map(|u| issue_user(ctx, &Some(u.clone()))).collect::<Vec<_>>(),
        "state": visibility_name(&issue.state),
        "is_locked": issue.locked,
        "comments": issue.comment_count,
        "created_at": issue.created_at,
        "updated_at": issue.updated_at,
        "closed_at": issue.closed_at,
        "due_date": issue.due_at,
        "pull_request": if issue.kind == IssueKind::PullRequest {
            json!({ "merged": false, "merged_at": null, "draft": false, "html_url": format!("{base}/{full}/pulls/{}", issue.number) })
        } else { Value::Null },
        "repository": {
            "id": issue.repository.get(),
            "name": text(repository, "name"),
            "owner": repository.get("owner").and_then(|o| o.get("login")).cloned().unwrap_or(Value::Null),
            "full_name": full,
        },
        "pin_order": issue.pin_position.unwrap_or(0),
    })
}

async fn pull_json(ctx: &Ctx, pull: &pulls::PullRequest, repository: &Value) -> Value {
    let base = ctx.base_url();
    let full = text(repository, "full_name");
    let issue = issue_json(ctx, &pull.issue, repository).await;
    let merged = pull.merged_at.is_some();
    let branch = |name: &str, sha: &str| {
        json!({
            "label": name,
            "ref": name,
            "sha": sha,
            "repo_id": pull.issue.repository.get(),
            "repo": repository,
        })
    };
    json!({
        "id": pull.issue.id.get(),
        "url": format!("{base}/{full}/pulls/{}", pull.issue.number),
        "number": pull.issue.number,
        "user": issue.get("user").cloned().unwrap_or(Value::Null),
        "title": pull.issue.title,
        "body": pull.issue.body,
        "labels": issue.get("labels").cloned().unwrap_or(json!([])),
        "milestone": issue.get("milestone").cloned().unwrap_or(Value::Null),
        "assignee": issue.get("assignee").cloned().unwrap_or(Value::Null),
        "assignees": issue.get("assignees").cloned().unwrap_or(json!([])),
        "requested_reviewers": [],
        "state": if pull.issue.state == issues::IssueState::Open { "open" } else { "closed" },
        "draft": pull.draft,
        "is_locked": pull.issue.locked,
        "comments": pull.issue.comment_count,
        "review_comments": 0,
        "additions": 0,
        "deletions": 0,
        "changed_files": 0,
        "html_url": format!("{base}/{full}/pulls/{}", pull.issue.number),
        "diff_url": format!("{base}/{full}/pulls/{}.diff", pull.issue.number),
        "patch_url": format!("{base}/{full}/pulls/{}.patch", pull.issue.number),
        "mergeable": true,
        "merged": merged,
        "merged_at": pull.merged_at,
        "merge_commit_sha": pull.merge_commit,
        "merged_by": null,
        "allow_maintainer_edit": false,
        "base": branch(&pull.base_branch, &pull.base_commit),
        "head": branch(&pull.head_branch, &pull.head_commit),
        "merge_base": pull.merge_base,
        "due_date": pull.issue.due_at,
        "created_at": pull.issue.created_at,
        "updated_at": pull.issue.updated_at,
        "closed_at": pull.issue.closed_at,
        "pin_order": 0,
    })
}

fn action_of(kind: &str) -> Option<(&'static str, &'static str)> {
    // (feed kind suffix) -> (issue event group, action)
    Some(match kind {
        "issue.opened" => ("issues", "opened"),
        "issue.edited" => ("issues", "edited"),
        "issue.closed" => ("issues", "closed"),
        "issue.reopened" => ("issues", "reopened"),
        "issue.assigned" => ("assign", "assigned"),
        "issue.unassigned" => ("assign", "unassigned"),
        "issue.label_added" | "issue.label_removed" => ("label", "label_updated"),
        "issue.milestone_changed" => ("milestone", "milestoned"),
        "issue.comment_created" => ("comment", "created"),
        "issue.comment_edited" => ("comment", "edited"),
        "issue.comment_deleted" => ("comment", "deleted"),
        _ => return None,
    })
}

async fn thread_events(ctx: &Ctx, row: &FeedRow, data: &Value) -> Result<Vec<Built>, Error> {
    let Some(number) = row.thread_number else {
        return Ok(Vec::new());
    };
    let by = IssueRef::new(RepoRef::Id(row.repository_id), number);
    let repository = repository_of(ctx, row, data).await;
    let sender = sender_of(ctx, row).await;
    let issue = match issues::get_issue(ctx, &Actor::System, by.clone()).await {
        Ok(issue) => issue,
        Err(Error::NotFound) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let is_pull = issue.kind == IssueKind::PullRequest;
    let pull = if is_pull {
        pulls::get_pull_request(ctx, &Actor::System, by).await.ok()
    } else {
        None
    };
    let kind = row.kind.as_str();
    let mut out = Vec::new();
    let base_branch = pull.as_ref().map(|p| p.base_branch.clone());

    // Pull request only events.
    if let Some(pull) = &pull {
        let pr = pull_json(ctx, pull, &repository).await;
        let mut push = |event: HookEvent, action: &str, extra: Value| {
            let mut body = json!({
                "action": action,
                "number": number,
                "pull_request": pr,
                "repository": repository,
                "sender": sender,
                "commit_id": "",
                "review": null,
            });
            if let (Some(o), Some(e)) = (body.as_object_mut(), extra.as_object()) {
                for (k, v) in e {
                    o.insert(k.clone(), v.clone());
                }
            }
            out.push(Built {
                event,
                branch: base_branch.clone(),
                body,
            });
        };
        match kind {
            "pull_request.head_moved" => push(HookEvent::PullRequestSync, "synchronized", json!({})),
            "pull_request.merged" => push(HookEvent::PullRequest, "closed", json!({})),
            "pull_review.submitted" => {
                let state = text(data, "state");
                let (event, kind_name) = match state.as_str() {
                    "approved" => (
                        HookEvent::PullRequestReviewApproved,
                        "pull_request_review_approved",
                    ),
                    "changes_requested" => (
                        HookEvent::PullRequestReviewRejected,
                        "pull_request_review_rejected",
                    ),
                    _ => (HookEvent::PullRequestReviewComment, "pull_request_review_comment"),
                };
                let content = match (number_of(data, "review"), ()) {
                    (Some(review), ()) => cove_store::reviews::get_review(
                        ctx.store().reader(),
                        issue.id,
                        cove_store::ids::ReviewId::new(review),
                    )
                    .await
                    .ok()
                    .flatten()
                    .map(|r| r.body)
                    .unwrap_or_default(),
                    _ => String::new(),
                };
                push(
                    event,
                    "reviewed",
                    json!({ "review": { "type": kind_name, "content": content } }),
                );
            }
            "pull_review.requested" => {
                push(HookEvent::PullRequestReviewRequest, "review_requested", json!({}))
            }
            "pull_review.request_removed" => {
                push(
                    HookEvent::PullRequestReviewRequest,
                    "review_request_removed",
                    json!({}),
                );
            }
            _ => {}
        }
    }
    if !out.is_empty() {
        return Ok(out);
    }
    // A merge also closes the pull request: the merge event above covers it.
    if kind == "issue.closed" && pull.as_ref().is_some_and(|p| p.merged_at.is_some()) {
        return Ok(Vec::new());
    }
    let Some((group, action)) = action_of(kind) else {
        return Ok(Vec::new());
    };
    let event =
        |issues_event: HookEvent, pull_event: HookEvent| if is_pull { pull_event } else { issues_event };
    let hook_event = match group {
        "issues" => event(HookEvent::Issues, HookEvent::PullRequest),
        "assign" => event(HookEvent::IssueAssign, HookEvent::PullRequestAssign),
        "label" => event(HookEvent::IssueLabel, HookEvent::PullRequestLabel),
        "milestone" => event(HookEvent::IssueMilestone, HookEvent::PullRequestMilestone),
        _ => event(HookEvent::IssueComment, HookEvent::PullRequestComment),
    };
    let action = if kind == "issue.milestone_changed" && data.get("to").is_none_or(Value::is_null) {
        "demilestoned"
    } else {
        action
    };
    let issue_value = issue_json(ctx, &issue, &repository).await;
    let body = if group == "comment" {
        let comment = match number_of(data, "comment") {
            Some(id) => cove_store::issues::get_entry(
                ctx.store().reader(),
                issue.id,
                cove_store::ids::TimelineId::new(id),
            )
            .await
            .ok()
            .flatten(),
            None => None,
        };
        let comment_json = match &comment {
            Some(c) => json!({
                "id": c.id.get(),
                "html_url": format!("{}/{}/issues/{number}#issuecomment-{}", ctx.base_url(), text(&repository, "full_name"), c.id.get()),
                "pull_request_url": "",
                "issue_url": "",
                "user": c.actor_id.map_or(Value::Null, |id| user_json(ctx, id.get(), c.actor_name.as_deref().unwrap_or(""), c.actor_display_name.as_deref().unwrap_or(""), None)),
                "original_author": "",
                "original_author_id": 0,
                "body": c.body,
                "created_at": c.created_at,
                "updated_at": c.updated_at,
            }),
            None => json!({ "id": number_of(data, "comment").unwrap_or(0), "body": "" }),
        };
        json!({
            "action": action,
            "issue": issue_value,
            "pull_request": pull.as_ref().map(|_| json!(null)).unwrap_or(Value::Null),
            "comment": comment_json,
            "repository": repository,
            "sender": sender,
            "is_pull": is_pull,
        })
    } else if is_pull {
        let pr = match &pull {
            Some(p) => pull_json(ctx, p, &repository).await,
            None => Value::Null,
        };
        json!({
            "action": action,
            "number": number,
            "pull_request": pr,
            "repository": repository,
            "sender": sender,
            "commit_id": "",
            "review": null,
        })
    } else {
        json!({
            "action": action,
            "number": number,
            "issue": issue_value,
            "repository": repository,
            "sender": sender,
            "commit_id": "",
        })
    };
    let body = fix_pull_comment(body, pull.as_ref(), ctx, &repository).await;
    Ok(vec![Built {
        event: hook_event,
        branch: base_branch,
        body,
    }])
}

async fn fix_pull_comment(
    mut body: Value,
    pull: Option<&pulls::PullRequest>,
    ctx: &Ctx,
    repository: &Value,
) -> Value {
    if let (Some(pull), Some(o)) = (pull, body.as_object_mut())
        && o.get("is_pull").and_then(Value::as_bool) == Some(true)
    {
        o.insert("pull_request".to_owned(), pull_json(ctx, pull, repository).await);
    }
    body
}

fn number_of(data: &Value, key: &str) -> Option<i64> {
    number(data, key)
}

async fn repository_events(ctx: &Ctx, row: &FeedRow, data: &Value) -> Result<Vec<Built>, Error> {
    let action = match row.kind.as_str() {
        "repository.created" => "created",
        "repository.deleted" => "deleted",
        "repository.transferred" => "transferred",
        "repository.updated" if data.get("previous_name").is_some_and(|v| !v.is_null()) => "renamed",
        _ => return Ok(Vec::new()),
    };
    let repository = repository_of(ctx, row, data).await;
    let sender = sender_of(ctx, row).await;
    let organization = Value::Null;
    Ok(vec![Built {
        event: HookEvent::Repository,
        branch: None,
        body: json!({
            "action": action,
            "repository": repository,
            "organization": organization,
            "sender": sender,
        }),
    }])
}

/// A Gitea `Release` (`modules/structs/release.go`) for the payload: the current state of the release;
/// a deleted release (or one that is gone) is made from what the event says.
async fn release_json(ctx: &Ctx, row: &FeedRow, data: &Value, repository: &Value) -> Value {
    let base = ctx.base_url();
    let full = text(repository, "full_name");
    let tag = text(data, "tag");
    let id = number(data, "release").unwrap_or(0);
    let current = crate::releases::get_release(
        ctx,
        &Actor::System,
        RepoRef::Id(row.repository_id),
        crate::releases::ReleaseSelector::Id(cove_store::ids::ReleaseId::new(id)),
    )
    .await
    .ok();
    let api = format!("{base}/api/v1/repos/{full}/releases/{id}");
    let Some(release) = current else {
        return json!({
            "id": id,
            "tag_name": tag,
            "target_commitish": "",
            "name": tag,
            "body": "",
            "url": api,
            "html_url": format!("{base}/{full}/releases/tag/{tag}"),
            "tarball_url": format!("{base}/{full}/archive/{tag}.tar.gz"),
            "zipball_url": format!("{base}/{full}/archive/{tag}.zip"),
            "upload_url": format!("{api}/assets"),
            "draft": data.get("draft").and_then(Value::as_bool).unwrap_or(false),
            "prerelease": data.get("prerelease").and_then(Value::as_bool).unwrap_or(false),
            "created_at": row.created_at,
            "published_at": row.created_at,
            "author": null,
            "assets": [],
        });
    };
    let author = match &release.author {
        Some(a) => user_by_id(ctx, a.id)
            .await
            .unwrap_or_else(|| user_json(ctx, a.id.get(), &a.name, "", None)),
        None => Value::Null,
    };
    let assets: Vec<Value> = release
        .assets
        .iter()
        .map(|a| {
            json!({
                "id": a.id.get(),
                "name": a.name,
                "size": a.size,
                "download_count": a.download_count,
                "created_at": a.created_at,
                "uuid": a.uuid,
                "browser_download_url": format!("{base}/{full}/releases/download/{}/{}", release.tag_name, a.name),
            })
        })
        .collect();
    json!({
        "id": release.id.get(),
        "tag_name": release.tag_name,
        "target_commitish": release.target,
        "name": release.title,
        "body": release.body,
        "url": api,
        "html_url": format!("{base}/{full}/releases/tag/{}", release.tag_name),
        "tarball_url": format!("{base}/{full}/archive/{}.tar.gz", release.tag_name),
        "zipball_url": format!("{base}/{full}/archive/{}.zip", release.tag_name),
        "upload_url": format!("{api}/assets"),
        "draft": release.draft,
        "prerelease": release.prerelease,
        "created_at": release.created_at,
        "published_at": release.published_at,
        "author": author,
        "assets": assets,
    })
}

/// Gitea's `ReleasePayload`: `action` is `published`, `updated` or `deleted`.
async fn release_events(ctx: &Ctx, row: &FeedRow, data: &Value) -> Result<Vec<Built>, Error> {
    let action = match row.kind.as_str() {
        "release.published" => "published",
        "release.updated" => "updated",
        "release.deleted" => "deleted",
        _ => return Ok(Vec::new()),
    };
    let repository = repository_of(ctx, row, data).await;
    let sender = sender_of(ctx, row).await;
    let release = release_json(ctx, row, data, &repository).await;
    Ok(vec![Built {
        event: HookEvent::Release,
        branch: None,
        body: json!({
            "action": action,
            "release": release,
            "repository": repository,
            "sender": sender,
        }),
    }])
}

/// Gitea's `PackagePayload`: `action` is `created` or `deleted`. The package is made from what the event
/// says (the version may be gone already).
async fn package_events(ctx: &Ctx, row: &FeedRow, data: &Value) -> Result<Vec<Built>, Error> {
    let action = match row.kind.as_str() {
        "package.created" => "created",
        "package.deleted" => "deleted",
        _ => return Ok(Vec::new()),
    };
    let repository = repository_of(ctx, row, data).await;
    let sender = sender_of(ctx, row).await;
    let owner_id = number(data, "owner").unwrap_or(0);
    let owner = match user_by_id(ctx, UserId::new(owner_id)).await {
        Some(owner) => owner,
        None => user_json(ctx, owner_id, &row.owner_name, "", None),
    };
    let base = ctx.base_url();
    let (kind, name, version) = (
        text(data, "package_type"),
        text(data, "name"),
        text(data, "version"),
    );
    let owner_name = text(&owner, "login");
    let creator = if action == "created" {
        sender.clone()
    } else {
        Value::Null
    };
    Ok(vec![Built {
        event: HookEvent::Package,
        branch: None,
        body: json!({
            "action": action,
            "repository": repository,
            "package": {
                "id": number(data, "version_id").unwrap_or(0),
                "owner": owner,
                "repository": repository,
                "creator": creator,
                "type": kind,
                "name": name,
                "version": version,
                "html_url": format!("{base}/{owner_name}/-/packages/{kind}/{name}/{version}"),
                "created_at": row.created_at,
            },
            "organization": null,
            "sender": sender,
        }),
    }])
}

async fn status_events(ctx: &Ctx, row: &FeedRow, data: &Value) -> Result<Vec<Built>, Error> {
    let repository = repository_of(ctx, row, data).await;
    let sender = sender_of(ctx, row).await;
    let full = text(&repository, "full_name");
    let base = ctx.base_url();
    let sha = text(data, "sha");
    let id = number(data, "status").unwrap_or(0);
    let now = row.created_at;
    Ok(vec![Built {
        event: HookEvent::Status,
        branch: None,
        body: json!({
            "commit": {
                "id": sha,
                "message": "",
                "url": format!("{base}/{full}/commit/{sha}"),
                "author": { "name": "", "email": "", "username": "" },
                "committer": { "name": "", "email": "", "username": "" },
                "verification": null,
                "timestamp": now,
                "added": [], "removed": [], "modified": [],
            },
            "context": text(data, "context"),
            "created_at": now,
            "description": text(data, "description"),
            "id": id,
            "repository": repository,
            "sender": sender,
            "sha": sha,
            "state": text(data, "state"),
            "target_url": text(data, "target_url"),
            "updated_at": now,
        }),
    }])
}

/// Cuts the payloads of a feed entry. An entry that is no hook event gives none.
pub(crate) async fn build(ctx: &Ctx, row: &FeedRow) -> Result<Vec<Built>, Error> {
    let data: Value = serde_json::from_str(&row.data).unwrap_or(Value::Null);
    match row.kind.as_str() {
        "repository.pushed" => push_events(ctx, row, &data).await,
        "commit_status.changed" => status_events(ctx, row, &data).await,
        k if k.starts_with("release.") => release_events(ctx, row, &data).await,
        k if k.starts_with("package.") => package_events(ctx, row, &data).await,
        k if k.starts_with("repository.") => repository_events(ctx, row, &data).await,
        _ => thread_events(ctx, row, &data).await,
    }
}

/// The payload of a test delivery: a push of the default branch with no commits. Without a repository
/// (organization and instance hooks) the sample names an empty repository.
pub(crate) async fn test_payload(ctx: &Ctx, repository: Option<RepoId>) -> Result<String, Error> {
    let base = ctx.base_url();
    let sender = user_json(ctx, 0, "system", "", None);
    let (repo_json, branch, sha) = match repository {
        Some(id) => {
            let repo = repos::get_repository(ctx, &Actor::System, RepoRef::Id(id)).await?;
            let owner = user_json(ctx, repo.owner.id.get(), &repo.owner.name, "", None);
            let head = ctx
                .repos()
                .resolve_revision(id.get(), &repo.default_branch, library_deadline(GIT_TIMEOUT))
                .await
                .map(|r| r.commit.to_hex())
                .unwrap_or_else(|_| "0".repeat(40));
            let branch = repo.default_branch.clone();
            (repository_json(ctx, &repo, owner), branch, head)
        }
        None => (
            json!({ "id": 0, "name": "test", "full_name": "test/test", "html_url": format!("{base}/test/test") }),
            "main".to_owned(),
            "0".repeat(40),
        ),
    };
    let zero = "0".repeat(sha.len());
    let body = json!({
        "ref": format!("refs/heads/{branch}"),
        "before": zero,
        "after": sha,
        "compare_url": "",
        "commits": [],
        "total_commits": 0,
        "head_commit": null,
        "repository": repo_json,
        "pusher": sender,
        "sender": sender,
    });
    serde_json::to_string(&body).map_err(|_| Error::Internal)
}
