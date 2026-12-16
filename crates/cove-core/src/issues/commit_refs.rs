//! Commits that mention issues (E10.8): closing keywords and reference events, driven by the push event.
//! Developer documentation: `docs/dev/closing-keywords.md`.
//!
//! # Flow
//!
//! 1. A push publishes [`Event::RepositoryPushed`]. The notification subscriber calls [`on_push`], which
//!    queues the job [`JOB`] (unique per push) when the push changed a branch. Nothing else happens in the
//!    request.
//! 2. The handler runs [`run_job`]: it lists the **new** commits of each pushed branch (at most
//!    [`MAX_COMMITS_PER_PUSH`] per push, default branch first, the rest is not scanned), reads the issues
//!    their messages name (`closing.rs`), and for each issue
//!    - checks that the pusher may read it (a pusher who cannot, creates nothing);
//!    - on the **default branch** with a keyword: closes or reopens it **as the pusher** through
//!      [`close_issue`] / [`reopen_issue`], so the permission rules of those functions decide (author or
//!      writer, repository not archived, dependencies). A refusal is skipped, logged at debug level, and
//!      leaves the plain reference;
//!    - on any other branch, or without keyword: adds the reference.
//! 3. Each (issue, repository, commit) has **one** `commit_referenced` entry, whatever its action:
//!    the same commit pushed to another branch or pushed again adds nothing. A commit first seen on a
//!    feature branch (reference only) that later reaches the default branch (a merge) still closes: the
//!    existing entry is upgraded to `close`/`reopen`. Once an entry records `close`/`reopen`, the commit is
//!    done for good (a later manual reopen is not undone by pushing the commit again).
//!
//! # Rules
//!
//! - Pull requests are never closed by a keyword (E11.5 closes issues on merge); they get the reference.
//! - A deploy key (no user) acts on the repository it pushed to only; other repositories are skipped.
//! - Tokens: the pusher's own rights apply (the token scopes of the push request are not carried over).
//! - Cross-repository targets need the pusher to be allowed to act there, as for any other call.
//! - Entries are visible to actors who may read the code of the commit's repository (`list_timeline`).

use std::collections::BTreeMap;
use std::time::Duration;

use cove_git::code as git;
use cove_store::ids::{IssueId, RepoId};
use cove_store::issues::{self as store, TimelineRow};
use cove_store::jobs::NewJob;
use cove_store::repos as repo_store;
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use super::closing::{CommitMention, KeywordAction, parse_commit_message};
use super::{
    CommitAction, IssueKind, IssueRef, IssueState, IssueUser, StateReason, TimelineEntry, TimelineEvent,
    close_issue, get_issue, reopen_issue,
};
use crate::actor::{Actor, UserActor};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::events::RepositoryPushed;
use crate::last_commits::JobFailure;
use crate::repos::RepoRef;
use crate::repos::Unit;
use crate::repos::access::{Db, Resolver, Wanted};

/// The name of the job that reads the commits of a push; register [`run_job`] under it.
pub const JOB: &str = "issues.commit_refs";

/// The most commits one push scans (all its branches together). Further commits are ignored, the rest of
/// the push is processed as usual.
pub const MAX_COMMITS_PER_PUSH: usize = 500;

const PAGE: usize = 100;
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// What the push did to an issue, as stored in the entry.
mod actions {
    pub(super) const REFERENCE: &str = "reference";
    pub(super) const CLOSE: &str = "close";
    pub(super) const REOPEN: &str = "reopen";
}

/// The repositories of the `commit_referenced` entries among `rows` whose code the actor may read, with
/// their owner and name.
pub(super) async fn visible_repositories(
    ctx: &Ctx,
    resolver: &mut Resolver<'_>,
    rows: &[TimelineRow],
) -> Result<BTreeMap<RepoId, (String, String)>, Error> {
    let mut seen: BTreeMap<RepoId, Option<(String, String)>> = BTreeMap::new();
    for id in rows
        .iter()
        .filter(|r| r.kind == super::kinds::COMMIT_REFERENCED)
        .filter_map(|r| r.ref_repo_id)
    {
        if seen.contains_key(&id) {
            continue;
        }
        let row = resolver.load(Db::Reader(ctx.store()), &RepoRef::Id(id)).await?;
        let names = row.as_ref().map(|r| (r.owner_name.clone(), r.name.clone()));
        let readable = match resolver
            .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Code))
            .await
        {
            Ok(_) => names,
            Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => None,
            Err(other) => return Err(other),
        };
        seen.insert(id, readable);
    }
    Ok(seen
        .into_iter()
        .filter_map(|(id, names)| names.map(|n| (id, n)))
        .collect())
}

/// The entry of a `commit_referenced` row, or `None` when the actor may not read the commit's repository.
pub(super) fn entry(
    row: TimelineRow,
    repositories: &BTreeMap<RepoId, (String, String)>,
) -> Option<TimelineEntry> {
    let (owner, repository) = repositories.get(&row.ref_repo_id?)?.clone();
    let action = match row.new_value.as_deref() {
        Some(actions::CLOSE) => CommitAction::Close,
        Some(actions::REOPEN) => CommitAction::Reopen,
        _ => CommitAction::Reference,
    };
    Some(TimelineEntry {
        id: row.id,
        actor: IssueUser::of(row.actor_id, row.actor_name, row.actor_display_name),
        created_at: row.created_at,
        event: TimelineEvent::CommitReferenced {
            owner,
            repository,
            commit: row.body,
            summary: row.old_value.unwrap_or_default(),
            action,
        },
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct RefChange {
    name: String,
    old: Option<String>,
    new: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Payload {
    repository: i64,
    /// The pusher; `None`: a deploy key.
    user: Option<i64>,
    refs: Vec<RefChange>,
}

/// Queues the job for a push (called by the notification subscriber). A push that changed no branch
/// queues nothing.
pub(crate) async fn on_push(ctx: &Ctx, user: Option<cove_store::ids::UserId>, pushed: &RepositoryPushed) {
    let refs: Vec<RefChange> = pushed
        .refs
        .iter()
        .filter(|r| r.name.starts_with("refs/heads/") && r.new.is_some())
        .map(|r| RefChange {
            name: r.name.clone(),
            old: r.old.clone(),
            new: r.new.clone(),
        })
        .collect();
    if refs.is_empty() {
        return;
    }
    let key: String = refs
        .iter()
        .map(|r| {
            format!(
                "{}@{}>{}",
                r.name,
                r.old.as_deref().unwrap_or("-"),
                r.new.as_deref().unwrap_or("-")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let payload = Payload {
        repository: pushed.repository.get(),
        user: user.map(|u| u.get()),
        refs,
    };
    let job = match NewJob::new(JOB)
        .payload(&payload)
        .map(|j| j.unique(format!("{}:{}:{}", JOB, pushed.repository.get(), key)))
    {
        Ok(job) => job.max_attempts(3),
        Err(e) => {
            tracing::error!(error = %e, "cannot build the commit reference job");
            return;
        }
    };
    if let Err(e) = crate::jobs::enqueue(ctx, &Actor::System, &job).await {
        tracing::error!(repo = %pushed.repository, error = %e, "cannot queue the commit reference job");
    }
}

fn retryable(e: impl std::fmt::Display) -> JobFailure {
    JobFailure {
        retryable: true,
        message: e.to_string(),
    }
}

/// A commit of the push.
struct Scanned {
    id: String,
    summary: String,
    message: String,
    on_default: bool,
}

/// The handler of the job [`JOB`]. `payload` is the job's JSON text. A repository or pusher that is gone is
/// success (nothing to do).
pub async fn run_job(ctx: &Ctx, payload: &str) -> Result<(), JobFailure> {
    let payload: Payload = serde_json::from_str(payload).map_err(|e| JobFailure {
        retryable: false,
        message: format!("invalid payload: {e}"),
    })?;
    let repo_id = RepoId::new(payload.repository);
    let Some(repo) = repo_store::get(ctx.store().reader(), repo_id)
        .await
        .map_err(retryable)?
    else {
        return Ok(());
    };
    let (actor, bound_to_repo) = match payload.user {
        Some(user) => {
            let Some(row) = user_store::get(ctx.store().reader(), cove_store::ids::UserId::new(user))
                .await
                .map_err(retryable)?
            else {
                return Ok(());
            };
            if row.state == "disabled" {
                return Ok(());
            }
            (
                Actor::User(UserActor::new(cove_store::ids::UserId::new(user), row.is_admin)),
                false,
            )
        }
        None => (Actor::System, true),
    };

    let commits = collect(ctx, repo_id, &repo.default_branch, &payload.refs).await?;
    let pusher = actor.user_id();
    for commit in &commits {
        for mention in parse_commit_message(&commit.message) {
            handle(ctx, &actor, pusher, bound_to_repo, repo_id, commit, &mention).await?;
        }
    }
    Ok(())
}

/// The new commits of the pushed branches, oldest first, each once, at most [`MAX_COMMITS_PER_PUSH`].
async fn collect(
    ctx: &Ctx,
    repo: RepoId,
    default_branch: &str,
    refs: &[RefChange],
) -> Result<Vec<Scanned>, JobFailure> {
    let default_ref = format!("refs/heads/{default_branch}");
    let mut ordered: Vec<&RefChange> = refs.iter().collect();
    ordered.sort_by_key(|r| r.name != default_ref);
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut commits: Vec<Scanned> = Vec::new();
    let mut budget = MAX_COMMITS_PER_PUSH;
    for change in ordered {
        let Some(new) = &change.new else { continue };
        let on_default = change.name == default_ref;
        // The commits this push brought: those of the new tip that the old tip (or, for a new branch, the
        // default branch) did not have.
        let mut exclusions: Vec<Vec<String>> = Vec::new();
        if let Some(old) = &change.old {
            exclusions.push(vec![old.clone()]);
        } else if !on_default {
            exclusions.push(vec![default_ref.clone()]);
        }
        exclusions.push(Vec::new());
        let mut found = None;
        for exclude in exclusions {
            match walk(ctx, repo, new, exclude, budget).await {
                Ok(list) => {
                    found = Some(list);
                    break;
                }
                // The excluded revision is gone (a forced push, an unborn default): walk without it.
                Err(e) => tracing::debug!(%repo, error = %e, "commit walk failed, trying without exclusion"),
            }
        }
        let Some(list) = found else { continue };
        budget = budget.saturating_sub(list.len());
        // Oldest first.
        for info in list.into_iter().rev() {
            let id = info.id.to_hex();
            match seen.get(&id) {
                Some(index) => commits[*index].on_default |= on_default,
                None => {
                    seen.insert(id.clone(), commits.len());
                    commits.push(Scanned {
                        id,
                        summary: info.summary().to_owned(),
                        message: info.message,
                        on_default,
                    });
                }
            }
        }
        if budget == 0 {
            tracing::warn!(%repo, cap = MAX_COMMITS_PER_PUSH, "push has more commits than are scanned for issue references");
            break;
        }
    }
    Ok(commits)
}

/// Up to `limit` commits of `rev` without the history of `exclude`, newest first.
async fn walk(
    ctx: &Ctx,
    repo: RepoId,
    rev: &str,
    exclude: Vec<String>,
    limit: usize,
) -> Result<Vec<git::CommitInfo>, Error> {
    let mut out: Vec<git::CommitInfo> = Vec::new();
    let mut resume: Option<git::LogResume> = None;
    while out.len() < limit {
        let page = ctx
            .repos()
            .log(
                repo.get(),
                git::LogQuery {
                    rev: rev.to_owned(),
                    exclude: exclude.clone(),
                    resume: resume.take(),
                    limit: PAGE.min(limit - out.len()),
                    ..git::LogQuery::default()
                },
                library_deadline(GIT_TIMEOUT),
            )
            .await
            .map_err(|e| {
                tracing::debug!(%repo, error = %e, "cannot walk the commits of a push");
                Error::Internal
            })?;
        out.extend(page.items);
        match page.next {
            Some(next) => resume = Some(next),
            None => break,
        }
    }
    out.truncate(limit);
    Ok(out)
}

/// One mention of one commit.
async fn handle(
    ctx: &Ctx,
    actor: &Actor,
    pusher: Option<cove_store::ids::UserId>,
    bound_to_repo: bool,
    repo: RepoId,
    commit: &Scanned,
    mention: &CommitMention,
) -> Result<(), JobFailure> {
    let target_repo = match &mention.repo {
        None => RepoRef::Id(repo),
        Some((owner, name)) => RepoRef::name(owner.clone(), name.clone()),
    };
    let target = IssueRef::new(target_repo, mention.number);
    let issue = match get_issue(ctx, actor, target.clone()).await {
        Ok(issue) => issue,
        Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => {
            tracing::debug!(%repo, commit = %commit.id, number = mention.number, "reference skipped: the pusher cannot read the issue");
            return Ok(());
        }
        Err(e) => return Err(retryable(e)),
    };
    if bound_to_repo && issue.repository != repo {
        tracing::debug!(%repo, commit = %commit.id, "reference skipped: a deploy key acts on its own repository only");
        return Ok(());
    }
    let known = store::get_commit_reference(ctx.store().reader(), issue.id, repo, &commit.id)
        .await
        .map_err(retryable)?;
    if known
        .as_ref()
        .is_some_and(|(_, action)| action != actions::REFERENCE)
    {
        return Ok(());
    }
    let wanted = mention
        .action
        .filter(|_| commit.on_default && issue.kind == IssueKind::Issue);
    if known.is_some() && wanted.is_none() {
        return Ok(());
    }

    // The effect first, then the record: a crash in between runs the effect again, which changes nothing.
    let mut done = actions::REFERENCE;
    // Closing or reopening acts on the issue in the repository the pusher named, as the pusher.
    let acting = IssueRef::new(RepoRef::Id(issue.repository), issue.number);
    match (wanted, issue.state) {
        (Some(KeywordAction::Close), IssueState::Open) => {
            match close_issue(ctx, actor, acting, StateReason::Completed).await {
                Ok(_) => done = actions::CLOSE,
                Err(Error::Internal | Error::DeadlineExceeded) => {
                    return Err(retryable("cannot close the issue"));
                }
                Err(e) => {
                    tracing::debug!(%repo, commit = %commit.id, issue = issue.number, error = %e, "closing skipped: the pusher may not close the issue")
                }
            }
        }
        (Some(KeywordAction::Close), IssueState::Closed) => done = actions::CLOSE,
        (Some(KeywordAction::Reopen), IssueState::Closed) => match reopen_issue(ctx, actor, acting).await {
            Ok(_) => done = actions::REOPEN,
            Err(Error::Internal | Error::DeadlineExceeded) => {
                return Err(retryable("cannot reopen the issue"));
            }
            Err(e) => {
                tracing::debug!(%repo, commit = %commit.id, issue = issue.number, error = %e, "reopening skipped: the pusher may not reopen the issue")
            }
        },
        (Some(KeywordAction::Reopen), IssueState::Open) => done = actions::REOPEN,
        (None, _) => {}
    }
    if known.is_some() && done == actions::REFERENCE {
        return Ok(());
    }
    record(ctx, issue.id, repo, commit, done, pusher)
        .await
        .map_err(retryable)
}

/// Writes or upgrades the entry of the commit on the issue.
async fn record(
    ctx: &Ctx,
    issue: IssueId,
    repo: RepoId,
    commit: &Scanned,
    action: &str,
    pusher: Option<cove_store::ids::UserId>,
) -> Result<(), Error> {
    let mut uow = ctx.write(&Actor::System).await?;
    match store::get_commit_reference(uow.tx(), issue, repo, &commit.id).await? {
        Some((entry, existing)) => {
            if existing == actions::REFERENCE && action != actions::REFERENCE {
                store::set_commit_reference_action(uow.tx(), entry, action).await?;
            }
        }
        None => {
            let now = uow.now();
            store::insert_commit_reference(
                uow.tx(),
                &store::NewCommitReference {
                    issue,
                    repository: repo,
                    commit: &commit.id,
                    summary: &commit.summary,
                    action,
                    actor_id: pusher,
                    now,
                },
            )
            .await?;
        }
    }
    uow.commit().await?;
    Ok(())
}
