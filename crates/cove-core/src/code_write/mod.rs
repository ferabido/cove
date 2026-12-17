//! Writing code: commits, branches, tags, repository initialization and patches (E07.8 to E07.11).
//! Developer documentation: `docs/dev/code-write.md`.
//!
//! The services of this module change the git data of a repository on behalf of an actor. They sit on the
//! typed write operations of `cove_git::write` (the library's tree editor, `commit_tree` and reference
//! transactions with an expected old value) and add what the forge decides:
//!
//! | Step | What |
//! |---|---|
//! | access | the actor must have **write** access to the code unit ([`repos::repository_for_git`](crate::repos), the same decision a push gets: archived repositories are read-only, a read-only token cannot write) and must be a user (the commit needs an author) |
//! | validation | every field of the input, all errors at once (`Invalid`) |
//! | protection | the [`RefProtection`] hook of the context says whether the reference may change (default: allow) |
//! | git work | the typed operation, with the deadline of the call |
//! | events | the change is recorded **like a push** ([`Event::RepositoryPushed`](crate::events::Event), the push time and size, the default branch of the first commit), so the web, MCP and `git push` leave the same traces |
//!
//! | Service | Module | Returns |
//! |---|---|---|
//! | [`commit_files`] | `commit` | a [`CommitOutcome`]: the new commit or the paths that conflict |
//! | [`initialize_repository`], [`init_templates`] | `init` | the first commit with README, `.gitignore`, license |
//! | [`create_branch`], [`rename_branch`], [`delete_branch`], [`create_tag`], [`delete_tag`] | `refs` | a [`RefResult`] |
//!
//! # Identity
//!
//! The author and committer of a commit are the acting user: their display name (the user name when none)
//! and their primary e-mail address. There is no "keep my address private" setting yet; when one exists
//! it belongs in [`commit_identity`], the one place that decides which address a commit carries.
//! `Actor::System` commits as the instance (`<instance name> <noreply@localhost>`). A deploy key has no user
//! and cannot commit through a service (it pushes with git).
//!
//! # Protection hook
//!
//! The protected-branch rules of M17 ([`crate::protection`]) are checked first by `protect`, then
//! [`RefProtection`], the hook for further rules, is consulted. The services call
//! it before they change a reference, with the repository, the actor, the full reference name, what
//! happens to it ([`RefChange`]) and, for commits, the paths touched. The default, [`AllowAll`], allows
//! everything. An implementation is set with `CtxBuilder::ref_protection`; a denial is the `Error` it
//! returns (normally `Forbidden`, or `Conflict` with its own code).
//!
//! # Concurrency
//!
//! A reference changes only through a transaction with an expected old value. Callers that built their
//! change on a state say so (`expected_tip`, the expected blob of a file); a branch that moved is
//! `Conflict` with [`codes::BRANCH_CHANGED`], a file that changed is a [`PathConflict`] in the outcome, and
//! nothing is written in either case. Without an expected tip a commit goes on top of the branch as it is
//! when the commit starts (a race with another writer is retried a few times).

mod commit;
pub(crate) mod init;
mod patch;
mod refs;

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, UNIX_EPOCH};

pub use commit::{
    ChangeKind, ChangedFile, CommitFiles, CommitOutcome, CommitResult, ConflictReason, ExpectedFile,
    FileData, FileMode, FileOp, MAX_COMMIT_BYTES, MAX_COMMIT_FILES, MAX_FILE_BYTES, MAX_MESSAGE_BYTES,
    PathConflict, commit_files, match_line_endings,
};
use cove_git::write::{Identity, WriteError};
use cove_store::ids::{RepoId, UserId};
use cove_store::users as user_store;
pub use init::{
    InitTemplates, InitializeRepository, InitializeResult, LicenseTemplate, RepositoryInit,
    create_initialized_repository, gitignore_template, init_templates, initialize_repository,
    license_template,
};
pub use patch::{
    ApplyPatch, CheckPatch, HunkReject, PatchFileResult, PatchFileState, PatchOutcome, PatchReport,
    apply_patch, check_patch,
};
pub use refs::{
    CreateBranch, CreateTag, DeleteBranch, DeleteTag, RefAction, RefKind, RefResult, RenameBranch,
    create_branch, create_tag, delete_branch, delete_tag, rename_branch,
};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes as base_codes};
use crate::repos::{self, RepoRef, Repository};

/// Codes of the `Conflict` errors of this module, besides the general ones of [`crate::codes`].
pub mod codes {
    /// The branch is not where the caller expected it, or it moved while the change was made. Read it
    /// again and decide again.
    pub const BRANCH_CHANGED: &str = "branch_changed";
    /// A new branch was asked for and a branch of that name exists.
    pub const BRANCH_EXISTS: &str = "branch_exists";
    /// The change would leave the tree as it is.
    pub const NOTHING_TO_COMMIT: &str = "nothing_to_commit";
    /// A reference is not where the caller expected it, or it moved while the change was made.
    pub const REFERENCE_CHANGED: &str = "reference_changed";
    /// A tag of that name exists.
    pub const TAG_EXISTS: &str = "tag_exists";
    /// Another reference clashes with the name: `a` exists and `a/b` is asked for, or the other way round.
    pub const NAME_CONFLICT: &str = "name_conflict";
    /// The default branch cannot be deleted; make another branch the default first.
    pub const DEFAULT_BRANCH: &str = "default_branch";
    /// The repository has commits already; only an empty repository can be initialized.
    /// The patch is not a readable unified diff.
    pub const PATCH_INVALID: &str = "patch_invalid";
    pub const NOT_EMPTY: &str = "not_empty";
}

/// Time for the git work of one write call (the deadline of the request, when earlier, cuts it short).
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// A boxed future, for the object-safe async [`RefProtection`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What happens to a reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefChange {
    /// The reference is created.
    Create,
    /// The reference moves forward with a new commit, or a tag is replaced.
    Update,
    /// The reference is deleted.
    Delete,
    /// The reference gets a new name (the request names the old one; the new one is `target`).
    Rename,
}

/// What a service is about to do to a reference, for [`RefProtection::check`].
#[derive(Debug)]
#[non_exhaustive]
pub struct ProtectionRequest<'a> {
    /// The repository.
    pub repository: RepoId,
    /// Who acts.
    pub actor: &'a Actor,
    /// The full reference name (`refs/heads/main`, `refs/tags/v1`).
    pub reference: &'a str,
    /// What happens to it.
    pub change: RefChange,
    /// For a rename: the full name the reference gets.
    pub target: Option<&'a str>,
    /// The paths a commit touches (empty for operations on references only).
    pub paths: &'a [String],
}

/// The protection rules of references, consulted by every service that writes (E07.8, E07.9, E07.11),
/// filled by the protected-branch rules of M17 (E11.16). Set it with `CtxBuilder::ref_protection`.
pub trait RefProtection: Send + Sync + 'static {
    /// `Ok(())` lets the change go ahead. An `Err` stops it before anything is written; it is returned
    /// to the caller as it is.
    fn check<'a>(
        &'a self,
        ctx: &'a Ctx,
        request: &'a ProtectionRequest<'a>,
    ) -> BoxFuture<'a, Result<(), Error>>;
}

/// The default [`RefProtection`]: every change is allowed.
#[derive(Clone, Copy, Debug, Default)]
pub struct AllowAll;

impl RefProtection for AllowAll {
    fn check<'a>(
        &'a self,
        _ctx: &'a Ctx,
        _request: &'a ProtectionRequest<'a>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Ok(()) })
    }
}

/// The repository the actor may write to, and the user who writes.
pub(crate) async fn authorize_write(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<(Repository, Option<UserId>), Error> {
    let repository = repos::repository_for_git(ctx, actor, repo, true).await?;
    let user = actor.user_id();
    // A deploy key has no user: it pushes with git, it does not commit through a service.
    if user.is_none() && !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    Ok((repository, user))
}

/// The identity commits and tags carry for `actor`, with the time of the context's clock: the display name
/// (the user name when empty) and the primary e-mail address, cleaned of what git refuses in an identity.
///
/// This is the one place that decides which address a commit carries: a "hide my address" setting would
/// substitute a no-reply address here.
pub async fn commit_identity(ctx: &Ctx, actor: &Actor) -> Result<Identity, Error> {
    let seconds = ctx
        .now()
        .to_system_time()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let (name, email) = match actor.user_id() {
        Some(id) => {
            let row = user_store::get(ctx.store().reader(), id)
                .await?
                .ok_or(Error::NotFound)?;
            let shown = if row.display_name.trim().is_empty() {
                row.name.clone()
            } else {
                row.display_name.clone()
            };
            (shown, row.email.clone())
        }
        None => (ctx.instance_name(), "noreply@localhost".to_owned()),
    };
    let clean = |text: &str| -> String {
        text.chars()
            .filter(|c| !matches!(c, '<' | '>' | '\0' | '\n' | '\r'))
            .collect::<String>()
            .trim()
            .to_owned()
    };
    let mut name = clean(&name);
    if name.is_empty() {
        name = "unknown".to_owned();
    }
    let email = clean(&email);
    Ok(Identity {
        name,
        email,
        seconds,
        offset_minutes: 0,
    })
}

/// Records the changed references like a push: the push time and size of the repository, the default
/// branch of a first commit and [`Event::RepositoryPushed`](crate::events::Event). A failure here is
/// logged, not returned: the git change is done and cannot be undone.
pub(crate) async fn record_push(
    ctx: &Ctx,
    actor: &Actor,
    repository: RepoId,
    updates: Vec<cove_git::receive::RefUpdate>,
) {
    let hooks = crate::git_receive::ReceiveHooks::new(ctx, actor, repository);
    if let Err(error) = hooks.record(&updates, &[]).await {
        tracing::error!(repo = %repository, %error, "cannot record a change made by a service");
    }
}

/// Checks the protection rules of the repository ([`crate::protection`]) and then asks the protection
/// hook: the check of every service that changes a reference directly. A service call is never a force
/// push: its update moves the reference forward.
pub(crate) async fn protect(
    ctx: &Ctx,
    actor: &Actor,
    repository: RepoId,
    reference: &str,
    change: RefChange,
    target: Option<&str>,
    paths: &[String],
) -> Result<(), Error> {
    use crate::protection::{PushAction, check_ref_change};
    match (change, target) {
        (RefChange::Create, _) => {
            check_ref_change(ctx, actor, repository, reference, PushAction::Create).await?;
        }
        (RefChange::Update, _) => {
            check_ref_change(ctx, actor, repository, reference, PushAction::Update).await?;
        }
        (RefChange::Delete, _) => {
            check_ref_change(ctx, actor, repository, reference, PushAction::Delete).await?;
        }
        (RefChange::Rename, target) => {
            check_ref_change(ctx, actor, repository, reference, PushAction::Delete).await?;
            if let Some(target) = target {
                check_ref_change(ctx, actor, repository, target, PushAction::Create).await?;
            }
        }
    }
    protect_hook(ctx, actor, repository, reference, change, target, paths).await
}

/// Asks the protection hook only: for a merge into a branch, which the rules of the branch judge
/// differently from a direct change ([`crate::pulls::merge_pull_request`]).
pub(crate) async fn protect_hook(
    ctx: &Ctx,
    actor: &Actor,
    repository: RepoId,
    reference: &str,
    change: RefChange,
    target: Option<&str>,
    paths: &[String],
) -> Result<(), Error> {
    let request = ProtectionRequest {
        repository,
        actor,
        reference,
        change,
        target,
        paths,
    };
    ctx.protection().check(ctx, &request).await
}

/// Maps a failure of the write operations: the caller's mistakes become `Invalid` or `Conflict` errors,
/// the rest is logged.
pub(crate) fn write_error(repo: RepoId, what: &'static str, error: WriteError) -> Error {
    match error {
        WriteError::Git(e) => crate::code::git_error(repo, what, e),
        WriteError::BranchNotFound => Error::invalid("branch", base_codes::UNKNOWN),
        WriteError::BranchExists => Error::conflict(codes::BRANCH_EXISTS),
        WriteError::StartNotFound => Error::invalid("start", base_codes::UNKNOWN),
        WriteError::TipChanged { .. } => Error::conflict(codes::BRANCH_CHANGED),
        WriteError::NothingToCommit => Error::conflict(codes::NOTHING_TO_COMMIT),
        WriteError::InvalidInput => Error::invalid("input", base_codes::INVALID),
        WriteError::InvalidName => Error::invalid("branch", base_codes::INVALID),
        WriteError::TagExists => Error::conflict(codes::TAG_EXISTS),
        WriteError::TagNotFound => Error::invalid("name", base_codes::UNKNOWN),
        WriteError::NameConflict => Error::conflict(codes::NAME_CONFLICT),
        WriteError::IsHead => Error::conflict(codes::DEFAULT_BRANCH),
        WriteError::Conflicts(_) => {
            tracing::error!(repo = %repo, what, "path conflicts reached the generic error mapping");
            Error::Internal
        }
        other => {
            tracing::error!(repo = %repo, what, error = %other, "a write operation failed");
            Error::Internal
        }
    }
}
