//! The patch service (E07.11): apply a unified diff to a branch as one commit, or check it first (dry run)
//! and learn per file which hunks do not apply.

use cove_git::receive::RefUpdate;
use cove_git::write::{self as git, NewBranch, WriteError};
use serde::Serialize;

use super::commit::{CommitResult, MAX_MESSAGE_BYTES, commit_result, is_object_id};
use super::{
    GIT_TIMEOUT, RefChange, authorize_write, codes as write_codes, commit_identity, protect, record_push,
    write_error,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, FieldError, codes};
use crate::repos::RepoRef;

/// The largest patch accepted, in bytes.
pub const MAX_PATCH_BYTES: usize = 32 * 1024 * 1024;

/// A hunk that did not apply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HunkReject {
    /// Its number in the file's patch, from 1.
    pub number: usize,
    /// The line the patch expected it at.
    pub old_start: usize,
    /// The hunk as in the patch (what git writes to a `.rej` file).
    pub text: String,
}

/// What happened to one file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PatchFileState {
    /// Applied completely.
    Applied,
    /// Applied by a three-way merge.
    Merged,
    /// A three-way merge left conflicts.
    Conflicted,
    /// Some hunks do not apply.
    Rejected {
        /// The hunks.
        hunks: Vec<HunkReject>,
    },
    /// The file does not apply at all.
    Failed {
        /// The applier's reason.
        reason: String,
    },
}

/// One file of the patch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PatchFileResult {
    /// The path before (absent: the patch creates the file).
    pub old_path: Option<String>,
    /// The path after (absent: the patch deletes the file).
    pub path: Option<String>,
    /// What happened.
    #[serde(flatten)]
    pub state: PatchFileState,
}

/// Per file results of a patch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Default)]
pub struct PatchReport {
    /// The files in patch order.
    pub files: Vec<PatchFileResult>,
    /// Notes of the applier.
    pub messages: Vec<String>,
}

impl PatchReport {
    /// Whether every file applies completely.
    #[must_use]
    pub fn applies_cleanly(&self) -> bool {
        self.files
            .iter()
            .all(|f| matches!(f.state, PatchFileState::Applied | PatchFileState::Merged))
    }
}

impl From<git::PatchReport> for PatchReport {
    fn from(report: git::PatchReport) -> Self {
        PatchReport {
            files: report
                .files
                .into_iter()
                .map(|f| PatchFileResult {
                    old_path: f.old_path,
                    path: f.path,
                    state: match f.status {
                        git::PatchFileStatus::Applied => PatchFileState::Applied,
                        git::PatchFileStatus::Merged => PatchFileState::Merged,
                        git::PatchFileStatus::Conflicted => PatchFileState::Conflicted,
                        git::PatchFileStatus::Rejected(hunks) => PatchFileState::Rejected {
                            hunks: hunks
                                .into_iter()
                                .map(|h| HunkReject {
                                    number: h.number,
                                    old_start: h.old_start,
                                    text: h.text,
                                })
                                .collect(),
                        },
                        git::PatchFileStatus::Failed(reason) => PatchFileState::Failed { reason },
                    },
                })
                .collect(),
            messages: report.messages,
        }
    }
}

/// A dry run.
#[derive(Clone, Debug)]
pub struct CheckPatch {
    /// The repository.
    pub repo: RepoRef,
    /// The revision to apply to (default: the default branch; none in a repository without commits).
    pub revision: Option<String>,
    /// The unified diff.
    pub patch: String,
    /// Leading path components to strip (default 1, as `git apply`).
    pub strip: Option<usize>,
    /// Fall back to a three-way merge where hunks do not apply.
    pub three_way: bool,
}

/// A patch applied to a branch.
#[derive(Clone, Debug)]
pub struct ApplyPatch {
    /// The repository.
    pub repo: RepoRef,
    /// The unified diff.
    pub patch: String,
    /// The short branch name.
    pub branch: String,
    /// Create the branch.
    pub create_branch: bool,
    /// The revision a new branch starts at (default: the default branch).
    pub start: Option<String>,
    /// The tip the patch is based on.
    pub expected_tip: Option<String>,
    /// The commit message.
    pub message: String,
    /// Append a `Signed-off-by` line.
    pub signoff: bool,
    /// Leading path components to strip (default 1).
    pub strip: Option<usize>,
    /// Fall back to a three-way merge where hunks do not apply.
    pub three_way: bool,
    /// Commit what applies and report the rest; without it any rejected hunk fails the patch.
    pub allow_partial: bool,
    /// Commit even when the tree does not change.
    pub allow_empty: bool,
}

/// The result of applying a patch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum PatchOutcome {
    /// Committed.
    Applied {
        /// The commit.
        commit: CommitResult,
        /// What happened per file (with `allow_partial` some files may be rejected).
        report: PatchReport,
    },
    /// Nothing was written: the patch does not apply.
    Rejected {
        /// What failed, per file.
        report: PatchReport,
    },
}

fn patch_input(
    patch: &str,
    strip: Option<usize>,
    three_way: bool,
    fields: &mut Vec<FieldError>,
) -> git::Patch {
    if patch.trim().is_empty() {
        fields.push(FieldError::new("patch", codes::REQUIRED));
    } else if patch.len() > MAX_PATCH_BYTES {
        fields.push(FieldError::new("patch", crate::code::codes::TOO_LARGE));
    }
    if strip.is_some_and(|n| n > 16) {
        fields.push(FieldError::new("strip", codes::OUT_OF_RANGE));
    }
    git::Patch {
        bytes: patch.as_bytes().to_vec(),
        strip,
        three_way,
    }
}

fn map_error(repo: crate::RepoId, what: &'static str, error: WriteError) -> Error {
    match error {
        WriteError::PatchInvalid(_) => Error::invalid("patch", write_codes::PATCH_INVALID),
        other => write_error(repo, what, other),
    }
}

/// Applies a patch in memory to a revision and reports per file what applies and which hunks are rejected.
/// Writes nothing visible. Needs read access like the code services; here write access, as it prepares a
/// write.
///
/// Errors: the access check as for [`commit_files`](super::commit_files); `Invalid` on `patch`
/// (`required`, `too_large`, `patch_invalid`), `revision` (`unknown`).
pub async fn check_patch(ctx: &Ctx, actor: &Actor, input: CheckPatch) -> Result<PatchReport, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let mut fields = Vec::new();
    let patch = patch_input(&input.patch, input.strip, input.three_way, &mut fields);
    if let Some(rev) = &input.revision
        && (rev.trim().is_empty() || rev.len() > 1024 || rev.contains('\0'))
    {
        fields.push(FieldError::new("revision", codes::INVALID));
    }
    if !fields.is_empty() {
        return Err(Error::Invalid { fields });
    }
    let revision = match &input.revision {
        Some(r) => Some(r.clone()),
        None if repository.empty => None,
        None => Some(repository.default_branch.clone()),
    };
    ctx.repos()
        .check_patch(
            repository.id.get(),
            git::CheckPatch { revision, patch },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map(Into::into)
        .map_err(|e| match e {
            WriteError::StartNotFound => Error::invalid("revision", codes::UNKNOWN),
            e => map_error(repository.id, "check_patch", e),
        })
}

/// Applies a patch to a branch as one commit authored by the actor.
///
/// A patch that does not apply is the outcome [`PatchOutcome::Rejected`] with the per-file report, not an
/// error; nothing is written then. Errors: as [`check_patch`] plus the branch errors of
/// [`commit_files`](super::commit_files) (`branch_changed`, `branch_exists`, `nothing_to_commit`).
pub async fn apply_patch(ctx: &Ctx, actor: &Actor, input: ApplyPatch) -> Result<PatchOutcome, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let repo_id = repository.id;
    let mut fields = Vec::new();
    let patch = patch_input(&input.patch, input.strip, input.three_way, &mut fields);
    if let Err(code) = crate::repos::rules::check_branch(&input.branch) {
        fields.push(FieldError::new("branch", code));
    }
    if let Some(tip) = &input.expected_tip
        && !is_object_id(tip)
    {
        fields.push(FieldError::new("expected_tip", codes::INVALID));
    }
    if input.message.trim().is_empty() {
        fields.push(FieldError::new("message", codes::REQUIRED));
    } else if input.message.len() > MAX_MESSAGE_BYTES {
        fields.push(FieldError::new("message", codes::TOO_LONG));
    }
    if !fields.is_empty() {
        return Err(Error::Invalid { fields });
    }

    let identity = commit_identity(ctx, actor).await?;
    let reference = format!("refs/heads/{}", input.branch);
    protect(
        ctx,
        actor,
        repo_id,
        &reference,
        if input.create_branch {
            RefChange::Create
        } else {
            RefChange::Update
        },
        None,
        &[],
    )
    .await?;
    let new_branch = input.create_branch.then(|| NewBranch {
        start: input
            .start
            .clone()
            .or_else(|| (!repository.empty).then(|| repository.default_branch.clone())),
    });
    let request = git::ApplyPatch {
        patch,
        branch: input.branch.clone(),
        new_branch,
        expected_tip: input.expected_tip.clone(),
        message: input.message.clone(),
        author: identity.clone(),
        committer: identity,
        signoff: input.signoff,
        allow_partial: input.allow_partial,
        allow_empty: input.allow_empty,
    };
    let storage = crate::signing::signing_storage(ctx, actor).await;
    let done = match storage
        .apply_patch(repo_id.get(), request, library_deadline(GIT_TIMEOUT))
        .await
    {
        Ok(done) => done,
        Err(WriteError::PatchFailed(report)) => {
            return Ok(PatchOutcome::Rejected {
                report: report.into(),
            });
        }
        Err(e) => return Err(map_error(repo_id, "apply_patch", e)),
    };
    record_push(
        ctx,
        actor,
        repo_id,
        vec![RefUpdate {
            name: reference.clone(),
            old: done.committed.old_tip,
            new: Some(done.committed.commit),
        }],
    )
    .await;
    Ok(PatchOutcome::Applied {
        commit: commit_result(done.committed, reference),
        report: done.report.into(),
    })
}
