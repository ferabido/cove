//! Commit statuses (E12.3): checks (a CI run, a linter, a deployment) report a state for a commit; the
//! statuses of a commit are combined into one state that the merge box and branch protection read.
//! Developer documentation: `docs/dev/hooks.md`.
//!
//! | Function | Who may |
//! |---|---|
//! | [`create_commit_status`] | whoever may write the code of the repository (a collaborator with write access, an administrator, the owner); a token needs `write:repository`. A deploy key cannot |
//! | [`list_commit_statuses`], [`get_combined_status`] | whoever may read the code of the repository (a token: `read:repository`) |
//! | [`combined_status_of_commit`] | **no permission check**: for services that have authorized the caller already (the merge box, branch protection) |
//!
//! # Model
//!
//! A status is identified by its **context** (`ci/build`) on a commit: a later report of the same context
//! updates the row (the creation time stays, the state, link and description are replaced) instead of
//! adding another, so a commit has at most one status per context ([`CONTEXTS_PER_COMMIT_MAX`]). The commit
//! is named by a full object id, an abbreviation or a branch or tag name; it is stored as the full id.
//! Statuses of a commit that a force push made unreachable stay with the commit.
//!
//! # Combining (ported from Gitea, MIT: `modules/commitstatus`, `CommitStatusStates.Combine`)
//!
//! Over the latest state of every context: any `error`, `failure` or `warning` makes the combined state
//! `failure`; otherwise it is `success` when there is at least one status and every one is `success` or
//! `skipped`; otherwise (a `pending` or `running` one, or no status at all) `pending`. A commit without
//! statuses has `total_count` 0, so callers that treat "no checks" differently ask for that.

use cove_store::Timestamp;
use cove_store::ids::{CommitStatusId, RepoId, UserId};
use cove_store::statuses::{self as store, NewStatus, StatusRow};
use serde::Serialize;

use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error, revision_of};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::events::{CommitStatusChange, Event};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

/// The most contexts one commit can have.
pub const CONTEXTS_PER_COMMIT_MAX: i64 = 200;
/// The longest context.
pub const CONTEXT_MAX_LEN: usize = 255;
/// The longest description.
pub const DESCRIPTION_MAX_LEN: usize = 1024;
/// The longest link.
pub const TARGET_URL_MAX_LEN: usize = 2048;

const STATUSES_LIST: &str = "commit_statuses";

/// The state of one check, or of a commit's checks combined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitState {
    /// Not finished or not started.
    Pending,
    /// Running (counts as pending when combined).
    Running,
    /// Passed.
    Success,
    /// Failed.
    Failure,
    /// Could not run, or broke.
    Error,
    /// Passed with a warning; combined as a failure.
    Warning,
    /// Not needed; combined as a success.
    Skipped,
}

impl CommitState {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Skipped => "skipped",
        }
    }

    /// The state of a name; `None` for an unknown one.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "success" => Self::Success,
            "failure" => Self::Failure,
            "error" => Self::Error,
            "warning" => Self::Warning,
            "skipped" => Self::Skipped,
            _ => return None,
        })
    }

    /// Whether the check is done and did not pass (`error`, `failure`, `warning`).
    pub fn is_bad(self) -> bool {
        matches!(self, Self::Error | Self::Failure | Self::Warning)
    }
}

/// Combines the states of the contexts of one commit (see the module documentation).
// Ported from Gitea (MIT), modules/commitstatus/commit_status.go (`CommitStatusStates.Combine`), see
// THIRD-PARTY-NOTICES.md.
pub fn combine(states: &[CommitState]) -> CommitState {
    let mut passed = 0;
    for state in states {
        match state {
            CommitState::Error | CommitState::Failure | CommitState::Warning => return CommitState::Failure,
            CommitState::Success | CommitState::Skipped => passed += 1,
            CommitState::Pending | CommitState::Running => {}
        }
    }
    if passed > 0 && passed == states.len() {
        CommitState::Success
    } else {
        CommitState::Pending
    }
}

/// The user who reported a status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct StatusCreator {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
}

/// A status of one context of a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitStatus {
    /// The id.
    pub id: CommitStatusId,
    /// The repository.
    pub repository: RepoId,
    /// The commit (hexadecimal).
    pub sha: String,
    /// The context.
    pub context: String,
    /// The state.
    pub state: CommitState,
    /// The link to the details; empty: none (user content).
    pub target_url: String,
    /// A short description; empty: none (user content).
    pub description: String,
    /// Who reported it last; `None` after that account was deleted.
    pub creator: Option<StatusCreator>,
    /// When the context was first reported.
    pub created_at: Timestamp,
    /// When it was last reported.
    pub updated_at: Timestamp,
}

impl CommitStatus {
    fn from_row(row: StatusRow) -> Result<Self, Error> {
        let state = CommitState::parse(&row.state).ok_or(Error::Internal)?;
        Ok(Self {
            id: row.id,
            repository: row.repository_id,
            sha: row.sha,
            context: row.context,
            state,
            target_url: row.target_url,
            description: row.description,
            creator: row.creator_id.map(|id| StatusCreator {
                id,
                name: row.creator_name.unwrap_or_default(),
            }),
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// The combined state of a commit with the statuses it was made of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CombinedStatus {
    /// The repository.
    pub repository: RepoId,
    /// The commit (hexadecimal).
    pub sha: String,
    /// The combined state; `pending` when there is no status (see `total_count`).
    pub state: CommitState,
    /// The number of contexts reported.
    pub total_count: u64,
    /// The statuses, ordered by context (at most [`CONTEXTS_PER_COMMIT_MAX`]).
    pub statuses: Vec<CommitStatus>,
}

/// Input of [`create_commit_status`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateCommitStatus {
    /// The repository.
    pub repo: RepoRef,
    /// The commit: an object id (full or abbreviated), a branch or a tag.
    pub revision: String,
    /// The context; `default` when empty.
    pub context: Option<String>,
    /// The state.
    pub state: CommitState,
    /// The link to the details (`http` or `https`).
    pub target_url: Option<String>,
    /// A short description.
    pub description: Option<String>,
}

fn check_context(context: &str) -> Result<(), &'static str> {
    if context.chars().count() > CONTEXT_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if context.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn check_description(text: &str) -> Result<(), &'static str> {
    if text.chars().count() > DESCRIPTION_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn check_target_url(text: &str) -> Result<(), &'static str> {
    if text.is_empty() {
        return Ok(());
    }
    if text.len() > TARGET_URL_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    match url::Url::parse(text) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => Ok(()),
        _ => Err(codes::INVALID),
    }
}

/// Reports the state of a check for a commit (Gitea: `POST /repos/{owner}/{repo}/statuses/{sha}`). A report
/// of an existing context updates it.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (of the repository); `Invalid` on `revision`
/// (`unknown`, `ambiguous`, `too_long`, `invalid`), `context` (`too_long`, `invalid`), `target_url`
/// (`too_long`, `invalid`) and `description` (`too_long`, `invalid`); `Conflict` with
/// [`codes::LIMIT_REACHED`] ([`CONTEXTS_PER_COMMIT_MAX`] contexts). Publishes
/// [`Event::CommitStatusChanged`].
pub async fn create_commit_status(
    ctx: &Ctx,
    actor: &Actor,
    input: CreateCommitStatus,
) -> Result<CommitStatus, Error> {
    let context = input
        .context
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .unwrap_or("default");
    let target_url = input.target_url.as_deref().map(str::trim).unwrap_or("");
    let description = input.description.as_deref().map(str::trim).unwrap_or("");
    let mut v = Validation::new();
    v.check("context", check_context(context));
    v.check("target_url", check_target_url(target_url));
    v.check("description", check_description(description));
    // Who may report, before anything is resolved: a private repository stays unknown to the others.
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::write(Unit::Code))
        .await?;
    let repository = granted.row().id;
    v.finish()?;

    let rev = revision_of(Some(&input.revision))?;
    let commit = ctx
        .repos()
        .resolve_revision(repository.get(), &rev, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(repository, "resolve the commit of a status", e))?
        .commit
        .to_hex();

    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &RepoRef::Id(repository)).await?;
    resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::write(Unit::Code))
        .await?;
    let now = uow.now();
    let creator = actor.user_id();
    let (id, created) = store::upsert(
        uow.tx(),
        &NewStatus {
            repository,
            sha: &commit,
            context,
            state: input.state.as_str(),
            target_url,
            description,
            creator,
            now,
        },
    )
    .await?;
    if created && store::count_of_commit(uow.tx(), repository, &commit).await? > CONTEXTS_PER_COMMIT_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    uow.publish(Event::CommitStatusChanged(CommitStatusChange::new(
        repository,
        id,
        commit,
        context.to_owned(),
        input.state.as_str().to_owned(),
        target_url.to_owned(),
        description.to_owned(),
        created,
    )));
    uow.commit().await?;
    // A pull request waiting for this check (auto-merge) may be ready now.
    crate::pulls::auto_merge_after_status(ctx, repository, &row.sha).await;
    CommitStatus::from_row(row)
}

/// Resolves the commit of a revision for reading and checks read access; returns the repository and the
/// commit.
async fn read_target(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    revision: &str,
) -> Result<(RepoId, String), Error> {
    let granted = crate::code::authorize(ctx, actor, repo).await?;
    let repository = granted.row().id;
    let rev = revision_of(Some(revision))?;
    let commit = ctx
        .repos()
        .resolve_revision(repository.get(), &rev, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(repository, "resolve the commit of a status", e))?
        .commit
        .to_hex();
    Ok((repository, commit))
}

/// Lists the statuses of a commit, ordered by context, one page at a time. Needs read access to the code.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `revision` and `cursor`.
pub async fn list_commit_statuses(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    revision: &str,
    page: PageRequest,
) -> Result<Page<CommitStatus>, Error> {
    let (repository, commit) = read_target(ctx, actor, &repo, revision).await?;
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(STATUSES_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows = store::list_of_commit(
        ctx.store().reader(),
        repository,
        &commit,
        after.as_deref(),
        limit + 1,
    )
    .await?;
    let items = rows
        .into_iter()
        .map(CommitStatus::from_row)
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |last| Cursor::encode(STATUSES_LIST, &last.context),
        |item| item,
    ))
}

/// The combined state of a commit with its statuses. Needs read access to the code.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `revision`.
pub async fn get_combined_status(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    revision: &str,
) -> Result<CombinedStatus, Error> {
    let (repository, commit) = read_target(ctx, actor, &repo, revision).await?;
    combined_status_of_commit(ctx, repository, &commit).await
}

/// The combined state of a commit of a repository, **without a permission check**: for services that have
/// authorized the actor already (the merge box of a pull request, branch protection's required checks).
/// `sha` is the full object id as stored (lowercase hexadecimal).
pub async fn combined_status_of_commit(
    ctx: &Ctx,
    repository: RepoId,
    sha: &str,
) -> Result<CombinedStatus, Error> {
    let rows = store::all_of_commit(
        ctx.store().reader(),
        repository,
        sha,
        CONTEXTS_PER_COMMIT_MAX as u32,
    )
    .await?;
    let statuses = rows
        .into_iter()
        .map(CommitStatus::from_row)
        .collect::<Result<Vec<_>, Error>>()?;
    let states: Vec<CommitState> = statuses.iter().map(|s| s.state).collect();
    Ok(CombinedStatus {
        repository,
        sha: sha.to_owned(),
        state: combine(&states),
        total_count: statuses.len() as u64,
        statuses,
    })
}

/// The combined state of a commit as part of its data (commit, branch and pull request): absent when
/// nothing was reported for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitStatusSummary {
    /// The combined state.
    pub state: CommitState,
    /// How many contexts reported.
    pub total_count: u64,
}

/// The summaries of `shas` of one repository, in one query, in the order given (`None`: no statuses).
/// Without a permission check: the caller has authorized the repository.
pub(crate) async fn summaries_of_commits(
    ctx: &Ctx,
    repository: RepoId,
    shas: &[String],
) -> Result<Vec<Option<CommitStatusSummary>>, Error> {
    if shas.is_empty() {
        return Ok(Vec::new());
    }
    let found = combined_states_of_commits(ctx, repository, shas).await?;
    Ok(shas
        .iter()
        .map(|sha| {
            found.get(sha).map(|(state, total_count)| CommitStatusSummary {
                state: *state,
                total_count: *total_count,
            })
        })
        .collect())
}

/// The combined state of several commits of one repository in one query: `(commit, state, count)` for the
/// commits that have statuses. Without a permission check, for pages of commits or pull requests the
/// caller has authorized.
pub async fn combined_states_of_commits(
    ctx: &Ctx,
    repository: RepoId,
    shas: &[String],
) -> Result<std::collections::BTreeMap<String, (CommitState, u64)>, Error> {
    let limit = (shas.len() as u32)
        .saturating_mul(CONTEXTS_PER_COMMIT_MAX as u32)
        .min(20_000);
    let rows = store::states_of_commits(ctx.store().reader(), repository, shas, limit).await?;
    let mut grouped: std::collections::BTreeMap<String, Vec<CommitState>> = std::collections::BTreeMap::new();
    for (sha, state) in rows {
        grouped
            .entry(sha)
            .or_default()
            .push(CommitState::parse(&state).ok_or(Error::Internal)?);
    }
    Ok(grouped
        .into_iter()
        .map(|(sha, states)| {
            let count = states.len() as u64;
            (sha, (combine(&states), count))
        })
        .collect())
}
