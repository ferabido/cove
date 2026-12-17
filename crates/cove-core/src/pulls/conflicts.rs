//! Resolving the conflicts of a pull request without a work tree (E11.35; docs/dev/pulls.md).
//!
//! [`get_merge_conflicts`] merges the base branch into the head branch in memory and returns the conflicted
//! files with the three sides and the merge's attempt (conflict markers). [`resolve_conflicts`] takes one
//! [`FileResolution`] for every conflicted file (the head's version, the base's version or edited content) and
//! commits the merge (parents head tip and base tip) onto the **head branch**: the same commit
//! [`update_branch`](super::update_branch) makes when nothing conflicts, so the pull request merges cleanly
//! afterwards. The head moves in one reference transaction whose expected old value is `expected_head`.
//!
//! Rules are those of [`update_branch`](super::update_branch): write access to the repository of the head
//! branch, an open pull request inside one repository (`cross_repository` otherwise), the protection hook
//! for an update of the head branch. Reading the conflicts needs read access only.

use cove_git::write::{self as git, WriteError};
use serde::{Deserialize, Serialize};

use super::{PullState, codes as pull_codes};
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, git_error};
use crate::code_write::{RefChange, authorize_write, commit_identity, protect, record_push};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, Validation, codes};
use crate::issues::IssueRef;
use crate::repos::RepoRef;

/// The most bytes of edited content for one file.
pub const MAX_RESOLUTION_BYTES: usize = 1024 * 1024;

/// One conflicted file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ConflictFile {
    /// The path.
    pub path: String,
    /// The file is binary or too large to show: it can be resolved with `head` or `base` only.
    pub binary: bool,
    /// The head branch deleted the file.
    pub head_deleted: bool,
    /// The base branch deleted the file.
    pub base_deleted: bool,
    /// The common ancestor's text, when it has one.
    pub ancestor: Option<String>,
    /// The head branch's text.
    pub head: Option<String>,
    /// The base branch's text.
    pub base: Option<String>,
    /// The merge's attempt with conflict markers: where an edit usually starts.
    pub merged: Option<String>,
}

/// The conflicts of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ConflictFiles {
    /// The head tip the files are about (`expected_head` of the resolution).
    pub head: String,
    /// The base tip the files are about.
    pub base: String,
    /// The conflicted files (at most 1,000, sorted).
    pub files: Vec<ConflictFile>,
    /// How many files conflict.
    pub total: u64,
}

/// What the result of one file is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionChoice {
    /// The head branch's version.
    Head,
    /// The base branch's version.
    Base,
    /// The `content` given.
    Content,
}

/// The resolution of one conflicted file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FileResolution {
    /// The path.
    pub path: String,
    /// What the result is.
    pub choice: ResolutionChoice,
    /// The text for [`ResolutionChoice::Content`].
    #[serde(default)]
    pub content: Option<String>,
}

/// Input of [`resolve_conflicts`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ResolveConflicts {
    /// The pull request.
    pub pull: IssueRef,
    /// The head tip the caller looked at; a head elsewhere is `Conflict head_changed`.
    #[serde(default)]
    pub expected_head: Option<String>,
    /// One resolution for every conflicted file.
    pub files: Vec<FileResolution>,
    /// The commit message; a default names the branches.
    #[serde(default)]
    pub message: Option<String>,
}

/// A resolution that was committed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ResolvedConflicts {
    /// The merge commit, the head tip now.
    pub head: String,
    /// The head tip before.
    pub old_head: String,
    /// The base tip that was merged.
    pub base: String,
    /// How many files were resolved.
    pub files: u64,
}

async fn open_pull(ctx: &Ctx, actor: &Actor, pull: &IssueRef) -> Result<super::PullRequest, Error> {
    let pull = super::get_pull_request(ctx, actor, pull.clone()).await?;
    if pull.is_cross_repository() {
        return Err(Error::conflict(pull_codes::CROSS_REPOSITORY));
    }
    if pull.pull_state != PullState::Open {
        return Err(Error::conflict(pull_codes::NOT_OPEN));
    }
    Ok(pull)
}

/// The files of an open pull request that conflict with its base (rules in the module documentation); an empty
/// list when it merges cleanly.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `cross_repository`, `not_open`, `head_deleted`,
/// `base_missing`, `up_to_date` (the head contains the base), `unrelated`.
pub async fn get_merge_conflicts(ctx: &Ctx, actor: &Actor, pull: IssueRef) -> Result<ConflictFiles, Error> {
    let pull = open_pull(ctx, actor, &pull).await?;
    let repo_id = pull.issue.repository;
    let found = ctx
        .repos()
        .merge_conflicts(
            repo_id.get(),
            pull.base_branch.clone(),
            pull.head_branch.clone(),
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| super::update_branch::failure(repo_id, e))?;
    let files = found
        .files
        .into_iter()
        .map(|f| {
            let text = |s: &Option<git::ConflictSide>| s.as_ref().and_then(|s| s.text.clone());
            let readable = |s: &Option<git::ConflictSide>| s.as_ref().is_none_or(|s| s.text.is_some());
            ConflictFile {
                binary: !(readable(&f.head) && readable(&f.theirs) && readable(&f.base)),
                head_deleted: f.head.is_none(),
                base_deleted: f.theirs.is_none(),
                ancestor: text(&f.base),
                head: text(&f.head),
                base: text(&f.theirs),
                merged: f.merged,
                path: f.path,
            }
        })
        .collect();
    Ok(ConflictFiles {
        head: found.head.to_hex(),
        base: found.base.to_hex(),
        files,
        total: found.total as u64,
    })
}

/// Commits the resolution of every conflicted file as a merge of the base into the head branch (rules in the
/// module documentation).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`, `cross_repository`,
/// `not_open`, `head_deleted`, `base_missing`, `up_to_date`, `unrelated`, `head_changed`,
/// `unresolved_conflicts` (a conflicted file has no resolution or one names a file that does not conflict);
/// `Invalid` on `files`, `expected_head` and `message`; whatever the protection hook returns. Records the change
/// like a push.
pub async fn resolve_conflicts(
    ctx: &Ctx,
    actor: &Actor,
    input: ResolveConflicts,
) -> Result<ResolvedConflicts, Error> {
    let pull = open_pull(ctx, actor, &input.pull).await?;
    let repo_id = pull.issue.repository;
    authorize_write(ctx, actor, RepoRef::Id(repo_id)).await?;
    let mut v = Validation::new();
    if let Some(id) = input.expected_head.as_deref()
        && !(id.len() >= 40 && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        v.check("expected_head", Err(codes::INVALID));
    }
    if input.files.is_empty() {
        v.check("files", Err(codes::REQUIRED));
    }
    super::merge::check_title_message(&mut v, None, input.message.as_deref());
    let mut resolutions = Vec::new();
    for file in &input.files {
        let resolution = match (&file.choice, &file.content) {
            (ResolutionChoice::Head, _) => git::Resolution::Head,
            (ResolutionChoice::Base, _) => git::Resolution::Base,
            (ResolutionChoice::Content, Some(text))
                if text.len() <= MAX_RESOLUTION_BYTES && !text.contains('\0') =>
            {
                git::Resolution::Content(text.clone().into_bytes())
            }
            (ResolutionChoice::Content, Some(_)) => {
                v.check("files", Err(codes::TOO_LONG));
                continue;
            }
            (ResolutionChoice::Content, None) => {
                v.check("files", Err(codes::REQUIRED));
                continue;
            }
        };
        resolutions.push((file.path.clone(), resolution));
    }
    v.finish()?;
    let head_ref = format!("refs/heads/{}", pull.head_branch);
    protect(ctx, actor, repo_id, &head_ref, RefChange::Update, None, &[]).await?;
    let committer = commit_identity(ctx, actor).await?;
    let message = input
        .message
        .clone()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| format!("Merge branch '{}' into {}", pull.base_branch, pull.head_branch));
    let resolved = match ctx
        .repos()
        .resolve_conflicts(
            repo_id.get(),
            git::ResolveConflicts {
                base_branch: pull.base_branch.clone(),
                head_branch: pull.head_branch.clone(),
                expected_head: input.expected_head.clone(),
                resolutions,
                message,
                committer,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
    {
        Ok(done) => done,
        Err(WriteError::MergeConflicts { .. } | WriteError::InvalidInput) => {
            return Err(Error::conflict(pull_codes::UNRESOLVED_CONFLICTS));
        }
        Err(WriteError::Git(e)) => return Err(git_error(repo_id, "resolve conflicts", e)),
        Err(error) => return Err(super::update_branch::failure(repo_id, error)),
    };
    record_push(
        ctx,
        actor,
        repo_id,
        vec![cove_git::receive::RefUpdate {
            name: head_ref,
            old: Some(resolved.old_head),
            new: Some(resolved.commit),
        }],
    )
    .await;
    Ok(ResolvedConflicts {
        head: resolved.commit.to_hex(),
        old_head: resolved.old_head.to_hex(),
        base: resolved.base.to_hex(),
        files: resolved.files as u64,
    })
}
