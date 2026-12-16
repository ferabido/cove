//! Opening a pull request (E11.1, E11.2): from two branches of the repository, with the title and body the
//! commits suggest unless the caller gives them.
//!
//! # What the commits suggest
//!
//! The commits of the head that the base lacks (at most `SUGGEST_COMMITS` (50) are looked at):
//!
//! - **one commit**: its subject is the title and the rest of its message the body (as Gitea and GitHub do);
//! - **several**: the head branch name is the title (`-` and `_` become spaces, the first letter is
//!   capitalized) and the body lists the subjects, oldest first, as `- subject` lines (a last line says
//!   when more commits exist);
//! - none: nothing is suggested (opening is refused with `Conflict no_changes`).

use cove_store::pulls::{self as store, NewPull, TrackedPull};
use serde::{Deserialize, Serialize};

use super::{PullRequest, codes as pull_codes, mergeability, track};
use crate::actor::Actor;
use crate::code::{self, GIT_TIMEOUT, ListCommits, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::issues::{self, IssueKind, IssueRef, policy};
use crate::page::PageRequest;
use crate::repos::access::{self, Authorized, Db, Resolver, Wanted};
use crate::repos::{RepoRef, rules};
use cove_git::GitError;
use cove_store::ids::RepoId;

/// The most commits looked at to suggest a title and body.
pub const SUGGEST_COMMITS: u32 = 50;

fn default_false() -> bool {
    false
}

/// Input of [`create_pull_request`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreatePullRequest {
    /// The repository: head and base are branches of it.
    pub repo: RepoRef,
    /// The head branch (short name): the work to merge.
    pub head: String,
    /// The base branch (short name); the default branch when absent.
    #[serde(default)]
    pub base: Option<String>,
    /// The title; derived from the commits when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// The body; derived from the commits when absent (an empty string is a body).
    #[serde(default)]
    pub body: Option<String>,
    /// Open it as a draft.
    #[serde(default = "default_false")]
    pub draft: bool,
}

/// Input of [`suggest_pull_request`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SuggestPullRequest {
    /// The repository.
    pub repo: RepoRef,
    /// The head branch.
    pub head: String,
    /// The base branch; the default branch when absent.
    #[serde(default)]
    pub base: Option<String>,
}

/// What opening a pull request from two branches would start with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullSuggestion {
    /// The head branch.
    pub head: String,
    /// The base branch (the default one when none was asked for).
    pub base: String,
    /// The suggested title; empty when the head has no commit the base lacks.
    pub title: String,
    /// The suggested body.
    pub body: String,
    /// The number of commits the head has that the base lacks, up to `SUGGEST_COMMITS` (50).
    pub commits: u32,
    /// There are more commits than `SUGGEST_COMMITS` (50).
    pub more_commits: bool,
    /// The head tip.
    pub head_commit: String,
    /// The base tip.
    pub base_commit: String,
    /// The merge base; `None`: unrelated histories.
    pub merge_base: Option<String>,
    /// An open pull request from this head to this base exists already (its number).
    pub existing: Option<i64>,
}

struct Prepared {
    repo: RepoId,
    suggestion: PullSuggestion,
}

/// `feature/new-thing_x` -> `Feature/new thing x` (Gitea's title for several commits).
fn humanize(branch: &str) -> String {
    let spaced: String = branch.replace(['-', '_'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

async fn tip(ctx: &Ctx, repo: RepoId, field: &'static str, branch: &str) -> Result<String, Error> {
    match ctx
        .repos()
        .resolve_revision(
            repo.get(),
            &format!("refs/heads/{branch}"),
            library_deadline(GIT_TIMEOUT),
        )
        .await
    {
        Ok(rev) => Ok(rev.commit.to_hex()),
        Err(GitError::RevisionNotFound) => Err(Error::invalid(field, codes::UNKNOWN)),
        Err(e) => Err(git_error(repo, "resolve a branch", e)),
    }
}

/// Reads the two branches and the commits between them; `granted` is the repository checked for reading
/// the pull requests unit.
async fn prepare(
    ctx: &Ctx,
    actor: &Actor,
    granted: &Authorized,
    repo_ref: &RepoRef,
    head: &str,
    base: Option<&str>,
) -> Result<Prepared, Error> {
    let repo = granted.row().id;
    let base = match base.map(str::trim).filter(|b| !b.is_empty()) {
        Some(base) => base.to_owned(),
        None => granted.row().default_branch.clone(),
    };
    let head = head.trim();
    let mut v = Validation::new();
    v.check("head", rules::check_branch(head));
    v.check("base", rules::check_branch(&base));
    v.finish()?;
    if head == base {
        return Err(Error::invalid("head", pull_codes::SAME_BRANCH));
    }
    let head_commit = tip(ctx, repo, "head", head).await?;
    let base_commit = tip(ctx, repo, "base", &base).await?;
    let merge_base = ctx
        .repos()
        .merge_base_of(
            repo.get(),
            &head_commit,
            &base_commit,
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "find the merge base", e))?
        .map(|id| id.to_hex());
    let existing = store::find_open_pair(ctx.store().reader(), repo, head, &base).await?;

    let mut list = ListCommits::new(RepoRef::Id(repo), Some(head_commit.clone()));
    list.exclude = vec![base_commit.clone()];
    list.page = PageRequest::first().with_limit(SUGGEST_COMMITS);
    let log = code::list_commits(ctx, actor, list).await?;
    let found = &log.commits.items;
    let count = u32::try_from(found.len()).unwrap_or(u32::MAX);
    let more = log.commits.next_cursor.is_some();
    let (title, body) = match found.as_slice() {
        [] => (String::new(), String::new()),
        [only] => {
            let details = code::get_commit(
                ctx,
                actor,
                code::GetCommit {
                    repo: repo_ref.clone(),
                    rev: Some(only.id.clone()),
                    containing: false,
                },
            )
            .await?;
            let message = details.commit.message.unwrap_or_default();
            let (subject, rest) = message.split_once('\n').unwrap_or((message.as_str(), ""));
            (subject.trim().to_owned(), rest.trim().to_owned())
        }
        many => {
            let mut body: Vec<String> = many.iter().rev().map(|c| format!("- {}", c.summary)).collect();
            if more {
                body.push("- ...and more commits".to_owned());
            }
            (humanize(head), body.join("\n"))
        }
    };
    Ok(Prepared {
        repo,
        suggestion: PullSuggestion {
            head: head.to_owned(),
            base,
            title,
            body,
            commits: count,
            more_commits: more,
            head_commit,
            base_commit,
            merge_base,
            existing,
        },
    })
}

/// The title and body that opening a pull request from `head` into `base` would start with, and the facts
/// of the two branches. Whoever may read the pull requests unit and the code may ask; it opens nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `head` / `base` (`required`, `invalid`,
/// `unknown` for a branch that does not exist, `same_branch`).
pub async fn suggest_pull_request(
    ctx: &Ctx,
    actor: &Actor,
    input: SuggestPullRequest,
) -> Result<PullSuggestion, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(super::UNIT))
        .await?;
    let prepared = prepare(
        ctx,
        actor,
        &granted,
        &input.repo,
        &input.head,
        input.base.as_deref(),
    )
    .await?;
    Ok(prepared.suggestion)
}

/// Opens a pull request from `head` into `base` (the default branch when absent) of one repository. Every
/// signed-in user who may read the pull requests unit may open one (Gitea's rule). Title and body come
/// from the commits when not given ([`suggest_pull_request`]). `refs/pull/<n>/head` is set, the
/// mergeability job is queued, and [`Event::IssueOpened`](crate::Event) is published (the notification
/// rules treat it like an issue).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (also for `System`, which is nobody);
/// `Conflict` `repository_archived`, `no_changes` (the head has nothing the base lacks),
/// `pull_request_exists` (an open pull request has the same two branches); `Invalid` on `head` / `base`
/// (`invalid`, `unknown`, `same_branch`, `no_merge_base`), `title` and `body`.
pub async fn create_pull_request(
    ctx: &Ctx,
    actor: &Actor,
    input: CreatePullRequest,
) -> Result<PullRequest, Error> {
    let mut resolver = Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(super::UNIT))
        .await?;
    policy::participate(actor, &granted, super::UNIT)?;
    let prepared = prepare(
        ctx,
        actor,
        &granted,
        &input.repo,
        &input.head,
        input.base.as_deref(),
    )
    .await?;
    let s = prepared.suggestion;
    if s.merge_base.is_none() {
        return Err(Error::invalid("base", pull_codes::NO_MERGE_BASE));
    }
    if s.commits == 0 {
        return Err(Error::conflict(pull_codes::NO_CHANGES));
    }
    if s.existing.is_some() {
        return Err(Error::conflict(pull_codes::PULL_REQUEST_EXISTS));
    }
    let title = input.title.as_deref().map_or(s.title.as_str(), str::trim);
    let body = input.body.as_deref().unwrap_or(&s.body);

    let repo = prepared.repo;
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::read(super::UNIT))
        .await?;
    if store::find_open_pair(uow.tx(), repo, &s.head, &s.base)
        .await?
        .is_some()
    {
        return Err(Error::conflict(pull_codes::PULL_REQUEST_EXISTS));
    }
    let issue = issues::open_item(
        &mut uow,
        &mut resolver,
        actor,
        &granted,
        IssueKind::PullRequest,
        title,
        body,
    )
    .await?;
    store::insert(
        uow.tx(),
        &NewPull {
            issue_id: issue.id,
            repository_id: repo,
            head_branch: &s.head,
            base_branch: &s.base,
            head_commit: &s.head_commit,
            base_commit: &s.base_commit,
            merge_base: s.merge_base.as_deref(),
            is_draft: input.draft,
        },
    )
    .await?;
    uow.enqueue(&mergeability::job(repo, &s.base_commit, &s.head_commit))
        .await?;
    let number = issue.number;
    let pull_row = store::get(uow.tx(), issue.id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;

    // The reference, outside the transaction (no git work while it is open). A failure is repaired by the
    // next push to the head branch or by `sync_pull_request`.
    if let Err(e) = ctx
        .repos()
        .set_pull_head(repo.get(), number, &s.head_commit, library_deadline(GIT_TIMEOUT))
        .await
    {
        tracing::error!(repo = %repo, number, error = %e, "cannot set the reference of a new pull request");
    }
    // A branch may have moved between the look at it and the commit.
    let tracked = TrackedPull {
        pull: pull_row,
        number,
    };
    if let Err(e) = track::sync_one(ctx, actor, repo, &tracked).await {
        tracing::warn!(repo = %repo, number, error = %e, "cannot look at a new pull request again");
    }
    super::get_pull_request(ctx, actor, IssueRef::new(RepoRef::Id(repo), number)).await
}
