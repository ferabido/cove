//! The `code_write` toolset (E07.12): `commit_files`, `apply_patch`, `create_branch`, `delete_branch`,
//! `create_tag` and `delete_tag`, over `cove_core::code_write`. The rules (who may write, protection,
//! conflicts) are in the services; the tools translate and name what they made: every result carries the
//! new commit (or tag object) and the full reference.

use cove_core::code_write::{
    self as cw, ApplyPatch, CheckPatch, CommitFiles, CommitOutcome, CommitResult, CreateBranch, CreateTag,
    DeleteBranch, DeleteTag, ExpectedFile, FileData, FileMode, FileOp, PatchFileState, PatchOutcome,
    PatchReport, RefResult,
};
use cove_core::repos::{self, RepoRef};
use cove_core::{Access, Error, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];

/// `commit_files`.
pub const COMMIT_FILES: ToolSpec = ToolSpec {
    name: "commit_files",
    title: "Commit file changes",
    description: "Create, change, delete and move files in ONE commit on a branch, authored by you. Each file is {action: write|delete|move, ...}; send a changed file whole, with the blob you read (expected_blob) so a concurrent change is caught. Paths that do not fit are returned together as status conflict and nothing is committed. create_branch starts a new branch at start (default: the default branch); in an empty repository the first commit creates it. Returns the commit, the reference and the changed files.",
    toolset: "code_write",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `apply_patch`.
pub const APPLY_PATCH: ToolSpec = ToolSpec {
    name: "apply_patch",
    title: "Apply a patch",
    description: "Apply a unified diff (git diff, diff -u) to a branch as ONE commit authored by you. With dry_run the patch is only checked: the result lists per file which hunks would be rejected. A patch with a rejected hunk is not committed (status rejected, with the rejected hunks per file) unless allow_partial is set, which commits what applies. Paths lose one leading component (a/, b/) unless strip says otherwise.",
    toolset: "code_write",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `create_branch`.
pub const CREATE_BRANCH: ToolSpec = ToolSpec {
    name: "create_branch",
    title: "Create a branch",
    description: "Create a branch at a revision (a branch, tag or commit id; default: the default branch). Fails with conflict branch_exists when the name is taken. Returns the full reference and the commit it points at.",
    toolset: "code_write",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_branch`.
pub const DELETE_BRANCH: ToolSpec = ToolSpec {
    name: "delete_branch",
    title: "Delete a branch",
    description: "Delete a branch. Its commits stay in the repository until garbage collection, but nothing names them any more. The default branch cannot be deleted (conflict default_branch). confirm must be the repository and branch as owner/name:branch. Give expected_tip (the commit you saw) to refuse the delete when the branch moved.",
    toolset: "code_write",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `create_tag`.
pub const CREATE_TAG: ToolSpec = ToolSpec {
    name: "create_tag",
    title: "Create a tag",
    description: "Create a tag at a revision (default: the default branch). Without a message the tag is lightweight; with a message it is annotated, tagged by you. Fails with conflict tag_exists when the name is taken. Returns the full reference and the commit.",
    toolset: "code_write",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_tag`.
pub const DELETE_TAG: ToolSpec = ToolSpec {
    name: "delete_tag",
    title: "Delete a tag",
    description: "Delete a tag (not the commit it points at). confirm must be the repository and tag as owner/name:tag. Give expected (the commit of a lightweight tag, the tag object of an annotated one) to refuse the delete when the tag changed.",
    toolset: "code_write",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(COMMIT_FILES, commit_files)
        .add(APPLY_PATCH, apply_patch)
        .add(CREATE_BRANCH, create_branch)
        .add(DELETE_BRANCH, delete_branch)
        .add(CREATE_TAG, create_tag)
        .add(DELETE_TAG, delete_tag);
}

/// The kind of file entry.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModeArg {
    // Plain `enum` in the schema: variants carry no doc comments on purpose.
    Regular,
    Executable,
    Symlink,
}

impl From<ModeArg> for FileMode {
    fn from(mode: ModeArg) -> FileMode {
        match mode {
            ModeArg::Regular => FileMode::Regular,
            ModeArg::Executable => FileMode::Executable,
            ModeArg::Symlink => FileMode::Symlink,
        }
    }
}

/// One change of `commit_files`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum FileChangeInput {
    /// Create or replace a file with the whole content.
    Write {
        /// The path in the repository, with `/`.
        path: String,
        /// The content as text (UTF-8). Give this or content_base64.
        #[serde(default)]
        content: Option<String>,
        /// The content as base64 (standard alphabet), for binary files.
        #[serde(default)]
        content_base64: Option<String>,
        /// The entry kind; an existing file keeps its kind, a new one is regular.
        #[serde(default)]
        mode: Option<ModeArg>,
        /// The blob id of the file as you read it: the commit conflicts when it changed. Omit to overwrite.
        #[serde(default)]
        expected_blob: Option<String>,
        /// The path must not exist yet (creating a new file).
        #[serde(default)]
        create_only: bool,
    },
    /// Delete a file.
    Delete {
        /// The path in the repository.
        path: String,
        /// The blob id of the file as you read it.
        #[serde(default)]
        expected_blob: Option<String>,
    },
    /// Move a file, optionally with new content. The new path must not exist.
    Move {
        /// The old path.
        from: String,
        /// The new path.
        to: String,
        /// New content as text; omit to keep the content.
        #[serde(default)]
        content: Option<String>,
        /// New content as base64; omit to keep the content.
        #[serde(default)]
        content_base64: Option<String>,
        /// The entry kind at the new place; omit to keep it.
        #[serde(default)]
        mode: Option<ModeArg>,
        /// The blob id of the file at `from` as you read it.
        #[serde(default)]
        expected_blob: Option<String>,
    },
}

fn data(
    text: Option<String>,
    base64: Option<String>,
    field: &'static str,
) -> Result<Option<FileData>, ToolError> {
    match (text, base64) {
        (Some(_), Some(_)) => Err(ToolError::invalid(field, "invalid")
            .with_message("Give either content or content_base64, not both.")),
        (Some(text), None) => Ok(Some(FileData::Text(text))),
        (None, Some(base64)) => Ok(Some(FileData::Base64(base64))),
        (None, None) => Ok(None),
    }
}

fn expected(blob: Option<String>) -> ExpectedFile {
    blob.map_or(ExpectedFile::Any, ExpectedFile::Blob)
}

impl FileChangeInput {
    pub(crate) fn into_op(self) -> Result<FileOp, ToolError> {
        Ok(match self {
            FileChangeInput::Write {
                path,
                content,
                content_base64,
                mode,
                expected_blob,
                create_only,
            } => FileOp::Write {
                path,
                content: data(content, content_base64, "files")?.unwrap_or(FileData::Text(String::new())),
                mode: mode.map(Into::into),
                expect: if create_only {
                    ExpectedFile::Absent
                } else {
                    expected(expected_blob)
                },
            },
            FileChangeInput::Delete { path, expected_blob } => FileOp::Delete {
                path,
                expect: expected(expected_blob),
            },
            FileChangeInput::Move {
                from,
                to,
                content,
                content_base64,
                mode,
                expected_blob,
            } => FileOp::Move {
                from,
                to,
                content: data(content, content_base64, "files")?,
                mode: mode.map(Into::into),
                expect: expected(expected_blob),
            },
        })
    }
}

/// Input of `commit_files`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitFilesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The branch (short name).
    pub branch: String,
    /// The commit message.
    pub message: String,
    /// The changes; a path appears once. 1 to 1000.
    pub files: Vec<FileChangeInput>,
    /// Create the branch (it must not exist yet).
    #[serde(default)]
    pub create_branch: bool,
    /// For a new branch: the revision it starts at; default the default branch.
    #[serde(default)]
    pub start: Option<String>,
    /// The commit the existing branch should point at; the call conflicts (branch_changed) when it moved. Not for create_branch.
    #[serde(default)]
    pub expected_tip: Option<String>,
    /// Add a Signed-off-by line.
    #[serde(default)]
    pub signoff: bool,
    /// Commit although the tree does not change.
    #[serde(default)]
    pub allow_empty: bool,
}

/// A path that does not fit.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PathConflictView {
    /// The path as given.
    pub path: String,
    /// invalid_path, duplicate, already_exists, not_found, changed, not_a_file or parent_not_a_directory.
    pub reason: String,
    /// For changed: the blob the path holds now; absent when it is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_blob: Option<String>,
}

/// A path a commit changed.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ChangedFileView {
    /// The path (the new path of a move).
    pub path: String,
    /// added, modified, deleted or moved.
    pub change: String,
    /// The old path of a move.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// The blob now at the path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

/// A made commit.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitView {
    /// The new commit id.
    pub commit: String,
    /// Its tree id.
    pub tree: String,
    /// Its parent commit; absent for a root commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The branch.
    pub branch: String,
    /// The full reference that moved, like refs/heads/main.
    pub reference: String,
    /// Whether the branch was created by this commit.
    pub created_branch: bool,
    /// The changed paths.
    pub files: Vec<ChangedFileView>,
}

impl From<CommitResult> for CommitView {
    fn from(c: CommitResult) -> CommitView {
        CommitView {
            commit: c.commit,
            tree: c.tree,
            parent: c.parent,
            branch: c.branch,
            reference: c.reference,
            created_branch: c.created_branch,
            files: c
                .files
                .into_iter()
                .map(|f| ChangedFileView {
                    path: f.path,
                    change: serde_json::to_value(f.change)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    from: f.from,
                    blob: f.blob,
                })
                .collect(),
        }
    }
}

/// The result of `commit_files`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CommitOutput {
    /// committed, or conflict (nothing was committed).
    pub status: String,
    /// The commit, when status is committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitView>,
    /// The paths that do not fit, when status is conflict: all of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<PathConflictView>,
    /// What to do next.
    pub message: String,
}

impl ToolOutput for CommitOutput {}

/// Turns the services' errors into tool errors with advice for the code_write conflicts.
fn tool_error(error: Error) -> ToolError {
    let advice = match &error {
        Error::Conflict { code } => match *code {
            cw::codes::BRANCH_CHANGED => Some(
                "The branch moved since the commit you based this on. Read the branch again (get_branch or list_commits), then redo the change on its new tip.",
            ),
            cw::codes::REFERENCE_CHANGED => Some(
                "The reference is not where you expected it, or it moved meanwhile. Read it again and decide again.",
            ),
            cw::codes::BRANCH_EXISTS => Some(
                "A branch of this name exists. Choose another name, or commit to it without create_branch.",
            ),
            cw::codes::TAG_EXISTS => {
                Some("A tag of this name exists. Choose another name, or delete the tag first.")
            }
            cw::codes::NAME_CONFLICT => Some(
                "Another branch or tag clashes with the name: one of them is a path prefix of the other (a and a/b).",
            ),
            cw::codes::DEFAULT_BRANCH => Some(
                "The default branch cannot be deleted. Make another branch the default first (update_repository).",
            ),
            cw::codes::NOTHING_TO_COMMIT => Some(
                "The change leaves the files as they are, so there is nothing to commit. Set allow_empty to commit anyway.",
            ),
            cw::codes::NOT_EMPTY => Some("The repository has commits already."),
            _ => None,
        },
        _ => None,
    };
    let tool = ToolError::from(error);
    match advice {
        Some(text) => tool.with_message(text),
        None => tool,
    }
}

async fn commit_files(call: ToolCall, input: CommitFilesInput) -> Result<CommitOutput, ToolError> {
    let files = input
        .files
        .into_iter()
        .map(FileChangeInput::into_op)
        .collect::<Result<Vec<_>, _>>()?;
    let outcome = cw::commit_files(
        call.ctx(),
        call.actor(),
        CommitFiles {
            repo: input.repository.into(),
            branch: input.branch,
            create_branch: input.create_branch,
            start: input.start,
            expected_tip: input.expected_tip,
            files,
            message: input.message,
            signoff: input.signoff,
            allow_empty: input.allow_empty,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(match outcome {
        CommitOutcome::Committed(commit) => CommitOutput {
            status: "committed".into(),
            message: format!("Committed {} to {}.", commit.commit, commit.reference),
            commit: Some(commit.into()),
            conflicts: Vec::new(),
        },
        CommitOutcome::Conflicts(conflicts) => CommitOutput {
            status: "conflict".into(),
            commit: None,
            message: "Nothing was committed: the listed paths do not fit the branch. Read the files again, fix the changes and call again.".into(),
            conflicts: conflicts
                .into_iter()
                .map(|c| PathConflictView {
                    path: c.path,
                    reason: serde_json::to_value(c.reason)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    actual_blob: c.actual_blob,
                })
                .collect(),
        },
    })
}

/// Input of `apply_patch`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyPatchInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The unified diff as text.
    pub patch: String,
    /// The branch the patch goes onto (short name).
    pub branch: String,
    /// The commit message; required unless dry_run.
    #[serde(default)]
    pub message: Option<String>,
    /// Only check the patch: nothing is committed.
    #[serde(default)]
    pub dry_run: bool,
    /// Create the branch (it must not exist yet).
    #[serde(default)]
    pub create_branch: bool,
    /// For a new branch: the revision it starts at; default the default branch.
    #[serde(default)]
    pub start: Option<String>,
    /// The commit the existing branch should point at; conflicts (branch_changed) when it moved. Not for create_branch.
    #[serde(default)]
    pub expected_tip: Option<String>,
    /// Leading path components to strip; default 1.
    #[serde(default)]
    #[schemars(range(min = 0, max = 16))]
    pub strip: Option<usize>,
    /// Use a three-way merge for hunks that do not apply directly.
    #[serde(default)]
    pub three_way: bool,
    /// Commit the hunks that apply and report the others.
    #[serde(default)]
    pub allow_partial: bool,
    /// Add a Signed-off-by line.
    #[serde(default)]
    pub signoff: bool,
    /// Commit although the tree does not change.
    #[serde(default)]
    pub allow_empty: bool,
}

/// A hunk that does not apply.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HunkView {
    /// The hunk's number in the file's patch, from 1.
    pub number: usize,
    /// The line the patch expected it at.
    pub old_start: usize,
    /// The hunk as in the patch (patch content).
    pub text: Untrusted,
}

/// What happened to one file of a patch.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PatchFileView {
    /// The path before; absent when the patch creates the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// The path after; absent when the patch deletes the file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// applied, merged, conflicted, rejected (some hunks) or failed (the file does not apply).
    pub state: String,
    /// The rejected hunks.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hunks: Vec<HunkView>,
    /// Why a file failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The result of `apply_patch`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PatchOutput {
    /// committed, rejected (the patch does not apply; nothing was committed) or checked (a dry run).
    pub status: String,
    /// For a dry run: whether the patch applies completely.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applies_cleanly: Option<bool>,
    /// The commit, when status is committed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitView>,
    /// Per file, in patch order.
    pub files: Vec<PatchFileView>,
    /// What to do next.
    pub message: String,
}

impl ToolOutput for PatchOutput {}

fn patch_files(report: PatchReport) -> Vec<PatchFileView> {
    report
        .files
        .into_iter()
        .map(|f| {
            let (state, hunks, reason) = match f.state {
                PatchFileState::Applied => ("applied", Vec::new(), None),
                PatchFileState::Merged => ("merged", Vec::new(), None),
                PatchFileState::Conflicted => ("conflicted", Vec::new(), None),
                PatchFileState::Rejected { hunks } => (
                    "rejected",
                    hunks
                        .into_iter()
                        .map(|h| HunkView {
                            number: h.number,
                            old_start: h.old_start,
                            text: Untrusted::bounded(&h.text, 4096),
                        })
                        .collect(),
                    None,
                ),
                PatchFileState::Failed { reason } => ("failed", Vec::new(), Some(reason)),
            };
            PatchFileView {
                old_path: f.old_path,
                path: f.path,
                state: state.to_owned(),
                hunks,
                reason,
            }
        })
        .collect()
}

async fn apply_patch(call: ToolCall, input: ApplyPatchInput) -> Result<PatchOutput, ToolError> {
    let repo: RepoRef = input.repository.into();
    if input.dry_run {
        let revision = if input.create_branch {
            input.start.clone()
        } else {
            Some(input.branch.clone())
        };
        let report = cw::check_patch(
            call.ctx(),
            call.actor(),
            CheckPatch {
                repo,
                revision,
                patch: input.patch,
                strip: input.strip,
                three_way: input.three_way,
            },
        )
        .await
        .map_err(tool_error)?;
        let clean = report.applies_cleanly();
        return Ok(PatchOutput {
            status: "checked".into(),
            applies_cleanly: Some(clean),
            commit: None,
            files: patch_files(report),
            message: if clean {
                "The patch applies completely. Nothing was committed.".into()
            } else {
                "Some hunks or files do not apply; see files. Nothing was committed.".into()
            },
        });
    }
    let Some(message) = input.message else {
        return Err(ToolError::invalid("message", "required"));
    };
    let outcome = cw::apply_patch(
        call.ctx(),
        call.actor(),
        ApplyPatch {
            repo,
            patch: input.patch,
            branch: input.branch,
            create_branch: input.create_branch,
            start: input.start,
            expected_tip: input.expected_tip,
            message,
            signoff: input.signoff,
            strip: input.strip,
            three_way: input.three_way,
            allow_partial: input.allow_partial,
            allow_empty: input.allow_empty,
        },
    )
    .await
    .map_err(tool_error)?;
    Ok(match outcome {
        PatchOutcome::Applied { commit, report } => PatchOutput {
            status: "committed".into(),
            applies_cleanly: None,
            message: format!("Committed {} to {}.", commit.commit, commit.reference),
            commit: Some(commit.into()),
            files: patch_files(report),
        },
        PatchOutcome::Rejected { report } => PatchOutput {
            status: "rejected".into(),
            applies_cleanly: None,
            commit: None,
            files: patch_files(report),
            message: "The patch does not apply; nothing was committed. Fix the listed files or hunks, or set allow_partial to commit what applies.".into(),
        },
    })
}

/// A branch or tag that was created or deleted.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RefOutput {
    /// branch or tag.
    pub kind: String,
    /// created or deleted.
    pub action: String,
    /// The short name.
    pub name: String,
    /// The full reference, like refs/heads/main or refs/tags/v1.
    pub reference: String,
    /// The commit it points at (a deleted reference: the commit it pointed at).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The tag object of an annotated tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_object: Option<String>,
    /// What happened.
    pub message: String,
}

impl ToolOutput for RefOutput {}

fn ref_output(done: RefResult) -> RefOutput {
    let kind = serde_json::to_value(done.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let action = serde_json::to_value(done.action)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let tag_object = done
        .annotated
        .then(|| done.new.clone().or_else(|| done.old.clone()))
        .flatten();
    RefOutput {
        message: format!(
            "{} {} ({}).",
            action_text(&action),
            done.reference,
            done.commit.as_deref().unwrap_or("-")
        ),
        kind,
        action,
        name: done.name,
        reference: done.reference,
        commit: done.commit,
        tag_object,
    }
}

fn action_text(action: &str) -> &'static str {
    match action {
        "created" => "Created",
        "deleted" => "Deleted",
        _ => "Changed",
    }
}

/// Input of `create_branch`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateBranchInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The new branch's short name.
    pub name: String,
    /// The revision it starts at (branch, tag, commit id); default the default branch.
    #[serde(default)]
    pub start: Option<String>,
}

async fn create_branch(call: ToolCall, input: CreateBranchInput) -> Result<RefOutput, ToolError> {
    cw::create_branch(
        call.ctx(),
        call.actor(),
        CreateBranch {
            repo: input.repository.into(),
            name: input.name,
            start: input.start,
        },
    )
    .await
    .map(ref_output)
    .map_err(tool_error)
}

/// Input of `delete_branch`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteBranchInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The branch's short name.
    pub name: String,
    /// The repository and branch as owner/name:branch, to confirm what is deleted. A wrong value changes nothing.
    pub confirm: String,
    /// The commit the branch points at as you saw it; the call conflicts when it moved.
    #[serde(default)]
    pub expected_tip: Option<String>,
}

/// `owner/name:ref`, checked against what the person typed: the repository without regard to case, the
/// reference name exactly.
async fn check_ref_confirm(
    call: &ToolCall,
    repository: RepositoryArg,
    name: &str,
    confirm: &str,
) -> Result<RepoRef, ToolError> {
    let repo = repos::get_repository(call.ctx(), call.actor(), repository.into()).await?;
    let wanted = format!("{}:{name}", repo.full_name);
    check_confirm(confirm, &wanted)?;
    if confirm.trim().rsplit_once(':').map(|(_, n)| n) != Some(name) {
        return Err(ToolError::invalid("confirm", "incorrect"));
    }
    Ok(RepoRef::Id(repo.id))
}

async fn delete_branch(call: ToolCall, input: DeleteBranchInput) -> Result<RefOutput, ToolError> {
    let repo = check_ref_confirm(&call, input.repository, &input.name, &input.confirm).await?;
    cw::delete_branch(
        call.ctx(),
        call.actor(),
        DeleteBranch {
            repo,
            name: input.name,
            expected_tip: input.expected_tip,
        },
    )
    .await
    .map(ref_output)
    .map_err(tool_error)
}

/// Input of `create_tag`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTagInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The tag's short name.
    pub name: String,
    /// The revision it points at (branch, tag, commit id); default the default branch.
    #[serde(default)]
    pub target: Option<String>,
    /// A message makes the tag annotated, tagged by you; omit for a lightweight tag.
    #[serde(default)]
    pub message: Option<String>,
}

async fn create_tag(call: ToolCall, input: CreateTagInput) -> Result<RefOutput, ToolError> {
    cw::create_tag(
        call.ctx(),
        call.actor(),
        CreateTag {
            repo: input.repository.into(),
            name: input.name,
            target: input.target,
            message: input.message,
        },
    )
    .await
    .map(ref_output)
    .map_err(tool_error)
}

/// Input of `delete_tag`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteTagInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The tag's short name.
    pub name: String,
    /// The repository and tag as owner/name:tag, to confirm what is deleted. A wrong value changes nothing.
    pub confirm: String,
    /// What the tag holds as you saw it (a lightweight tag's commit, an annotated tag's tag object).
    #[serde(default)]
    pub expected: Option<String>,
}

async fn delete_tag(call: ToolCall, input: DeleteTagInput) -> Result<RefOutput, ToolError> {
    let repo = check_ref_confirm(&call, input.repository, &input.name, &input.confirm).await?;
    cw::delete_tag(
        call.ctx(),
        call.actor(),
        DeleteTag {
            repo,
            name: input.name,
            expected: input.expected,
        },
    )
    .await
    .map(ref_output)
    .map_err(tool_error)
}
