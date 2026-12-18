//! Editing a pull request (E11.2): title, body, the draft flag and the base branch.
//!
//! Title and body are the issue's ([`issues::update_issue`]: history of edits, mentions, references, the
//! `TitleChanged` entry); the draft flag and the base branch are the pull request's. Who may: its author and
//! whoever writes the pull requests unit (as for issues). Everything is checked before anything is
//! written; the title/body edit and the pull request edit are two transactions, in that order.
//!
//! Changing the base re-tracks the pair: the new base tip and the merge base of the tracked head and it are
//! stored, the timeline gets `PullBaseChanged`, the mergeability job is queued for the new pair.
//! `PullConvertedToDraft` / `PullReadyForReview` record the draft flag. Both need the pull request to be open
//! (`Conflict not_open`).

use cove_git::GitError;
use cove_store::pulls::{self as store, NewPullEntry, Tracking};
use serde::Deserialize;

use super::{PullRequest, PullState, codes as pull_codes, mergeability};
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::events::{Event, IssueChange, IssueEdited};
use crate::issues::{self, IssueKind, IssueRef, UpdateIssue, kinds, policy};
use crate::repos::access;
use crate::repos::rules;

/// Input of [`update_pull_request`]: the fields to change. Fields equal to the stored ones change nothing.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdatePullRequest {
    /// The pull request.
    pub pull: IssueRef,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new body.
    #[serde(default)]
    pub body: Option<String>,
    /// Turn it into a draft (`true`) or mark it ready for review (`false`).
    #[serde(default)]
    pub draft: Option<bool>,
    /// Another base branch (short name) of the same repository.
    #[serde(default)]
    pub base: Option<String>,
}

/// Edits a pull request.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `not_open`
/// (draft flag or base of a merged or closed pull request), `pull_request_exists` (an open pull request has
/// the new pair); `Invalid` on `title`, `body`, `base` (`invalid`, `unknown`, `same_branch`,
/// `no_merge_base`). Publishes `IssueEdited` (`title`, `body`, `draft`, `base`) for what changed.
pub async fn update_pull_request(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdatePullRequest,
) -> Result<PullRequest, Error> {
    let current = super::get_pull_request(ctx, actor, input.pull.clone()).await?;
    // The permission first, so nobody learns more than they may.
    {
        let mut resolver = access::Resolver::new(ctx, actor);
        let (granted, row, kind) = issues::read_issue(ctx, &mut resolver, &input.pull).await?;
        policy::change(actor, &granted, kind.unit(), row.author_id)?;
    }
    let new_draft = input.draft.filter(|d| *d != current.draft);
    let new_base = input
        .base
        .as_deref()
        .map(str::trim)
        .filter(|b| *b != current.base_branch);
    if (new_draft.is_some() || new_base.is_some()) && current.pull_state != PullState::Open {
        return Err(Error::conflict(pull_codes::NOT_OPEN));
    }
    let repo = current.issue.repository;
    let mut base_tracking: Option<(String, String, Option<String>)> = None;
    if let Some(base) = new_base {
        rules::check_branch(base).map_err(|code| Error::invalid("base", code))?;
        if base == current.head_branch
            && current.head_repository.is_none()
            && current.flow == super::PullFlow::Branch
        {
            return Err(Error::invalid("base", pull_codes::SAME_BRANCH));
        }
        let tip = match ctx
            .repos()
            .resolve_revision(
                repo.get(),
                &format!("refs/heads/{base}"),
                library_deadline(GIT_TIMEOUT),
            )
            .await
        {
            Ok(rev) => rev.commit.to_hex(),
            Err(GitError::RevisionNotFound) => return Err(Error::invalid("base", codes::UNKNOWN)),
            Err(e) => return Err(git_error(repo, "resolve a branch", e)),
        };
        let merge_base = ctx
            .repos()
            .merge_base_of(
                repo.get(),
                &current.head_commit,
                &tip,
                library_deadline(GIT_TIMEOUT),
            )
            .await
            .map_err(|e| git_error(repo, "find the merge base", e))?
            .map(|id| id.to_hex());
        if merge_base.is_none() {
            return Err(Error::invalid("base", pull_codes::NO_MERGE_BASE));
        }
        let head_repo = current.head_repository.as_ref().and_then(|h| h.id);
        let taken = if current.flow == super::PullFlow::Agit {
            store::open_agit(ctx.store().reader(), repo, &current.head_branch, base)
                .await?
                .is_some()
        } else {
            store::find_open_pair(ctx.store().reader(), repo, head_repo, &current.head_branch, base)
                .await?
                .is_some()
        };
        if taken {
            return Err(Error::conflict(pull_codes::PULL_REQUEST_EXISTS));
        }
        base_tracking = Some((base.to_owned(), tip, merge_base));
    }

    // Ready for review also removes the draft prefix of the title; a title edit that adds or removes one
    // changes the effective draft state and the timeline says so.
    let prefixes = ctx.draft_prefixes();
    let mut new_title = input.title.clone();
    if new_draft == Some(false) {
        let title = new_title.as_deref().unwrap_or(&current.issue.title);
        if super::title_prefix(title, prefixes).is_some() {
            new_title = Some(super::strip_draft_prefixes(title, prefixes));
        }
    }
    let mut title_draft: Option<bool> = None;
    if new_draft.is_none()
        && current.pull_state == PullState::Open
        && let Some(title) = new_title.as_deref()
    {
        let flag = store::get(ctx.store().reader(), current.issue.id)
            .await?
            .is_some_and(|row| row.is_draft);
        let after = flag || super::title_prefix(title.trim(), prefixes).is_some();
        if after != current.draft {
            title_draft = Some(after);
        }
    }
    if new_title.is_some() || input.body.is_some() {
        issues::update_issue(
            ctx,
            actor,
            UpdateIssue {
                issue: input.pull.clone(),
                title: new_title,
                body: input.body.clone(),
            },
        )
        .await?;
    }
    if new_draft.is_none() && title_draft.is_none() && base_tracking.is_none() {
        return super::get_pull_request(ctx, actor, input.pull).await;
    }

    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = issues::load_issue(&mut uow, &mut resolver, &input.pull).await?;
    policy::change(actor, &granted, kind.unit(), row.author_id)?;
    if kind != IssueKind::PullRequest || row.is_closed {
        return Err(Error::conflict(pull_codes::NOT_OPEN));
    }
    let now = uow.now();
    let by = actor.user_id();
    let mut changed: Vec<&'static str> = Vec::new();
    if let Some(draft) = new_draft.or(title_draft) {
        if new_draft.is_some() {
            store::set_draft(uow.tx(), row.id, draft, now).await?;
        }
        store::insert_entry(
            uow.tx(),
            &NewPullEntry {
                issue_id: row.id,
                kind: if draft {
                    kinds::PULL_CONVERTED_TO_DRAFT
                } else {
                    kinds::PULL_READY_FOR_REVIEW
                },
                actor_id: by,
                old_value: None,
                new_value: None,
                commit_count: None,
                now,
            },
        )
        .await?;
        changed.push("draft");
    }
    if let Some((base, tip, merge_base)) = &base_tracking {
        let fresh = store::get(uow.tx(), row.id).await?.ok_or(Error::Internal)?;
        if store::find_open_pair(uow.tx(), repo, fresh.head_repository_id, &fresh.head_branch, base)
            .await?
            .is_some()
        {
            return Err(Error::conflict(pull_codes::PULL_REQUEST_EXISTS));
        }
        store::set_base(
            uow.tx(),
            row.id,
            base,
            &Tracking {
                head_commit: &fresh.head_commit,
                base_commit: tip,
                merge_base: merge_base.as_deref(),
                head_deleted: fresh.head_deleted,
            },
            now,
        )
        .await?;
        store::insert_entry(
            uow.tx(),
            &NewPullEntry {
                issue_id: row.id,
                kind: kinds::PULL_BASE_CHANGED,
                actor_id: by,
                old_value: Some(&fresh.base_branch),
                new_value: Some(base),
                commit_count: None,
                now,
            },
        )
        .await?;
        if !fresh.head_deleted {
            uow.enqueue(&mergeability::job(repo, tip, &fresh.head_commit))
                .await?;
        }
        changed.push("base");
    }
    let ready_or_moved = changed.contains(&"draft") || changed.contains(&"base");
    uow.publish(Event::IssueEdited(IssueEdited::new(
        IssueChange::new(row.repository_id, row.id, row.number),
        changed,
    )));
    uow.commit().await?;
    // The code owners are asked once the pull request is ready for review (E11.29), and again when it
    // got a new base (the file is read from the base) or auto-merge may have become possible (E11.28).
    if ready_or_moved {
        super::codeowners::auto_request(ctx, current.issue.repository, current.issue.number).await;
        super::auto_merge_after_change(ctx, vec![current.issue.id]).await;
    }
    super::get_pull_request(ctx, actor, input.pull).await
}
