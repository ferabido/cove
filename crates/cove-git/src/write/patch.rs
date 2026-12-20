//! Applying a unified diff to a branch as one commit (E07.11), with a dry run that reports the hunks that
//! do not apply, per file. The library's `apply_to_tree` is the engine: the patch is applied to the tree of
//! the branch's tip in memory, as `git apply --cached` followed by `git write-tree` would.

use crate::code::{Located, locate, rev, split_path};
use crate::executor::Deadline;
use crate::write::commit::{Target, commit_onto, finish_message};
use crate::write::{ChangeKind, ChangedFile, Committed, Identity, NewBranch, WriteError};
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// The patch and how it is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patch {
    /// The unified diff, as `git diff`, `git format-patch` or `diff -u` write it (one patch; a mailbox of
    /// several messages is not accepted).
    pub bytes: Vec<u8>,
    /// How many leading path components to strip (`-p<n>`); `None`: one, as git does.
    pub strip: Option<usize>,
    /// Fall back to a three-way merge for hunks that do not apply directly (needs the preimage blobs named
    /// on the `index` lines to be in the repository).
    pub three_way: bool,
}

/// A dry run: the patch against a revision, nothing is written to a reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckPatch {
    /// The revision (branch, tag, commit id) to apply to; `None`: the empty tree (a repository without
    /// commits).
    pub revision: Option<String>,
    /// The patch.
    pub patch: Patch,
}

/// A patch applied to a branch as one commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyPatch {
    /// The patch.
    pub patch: Patch,
    /// The short branch name.
    pub branch: String,
    /// `Some`: the branch is created (see [`NewBranch`]); `None`: it must exist.
    pub new_branch: Option<NewBranch>,
    /// The tip the caller based the patch on (hexadecimal commit id).
    pub expected_tip: Option<String>,
    /// The commit message.
    pub message: String,
    /// The author.
    pub author: Identity,
    /// The committer.
    pub committer: Identity,
    /// Append a `Signed-off-by` line of the committer.
    pub signoff: bool,
    /// Commit the hunks that apply and report the others; without it one hunk that does not apply fails
    /// the whole patch.
    pub allow_partial: bool,
    /// Make the commit although the tree does not change.
    pub allow_empty: bool,
}

/// One hunk that did not apply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectedHunk {
    /// Its number in the file's patch, from 1.
    pub number: usize,
    /// The line where the patch expected it (`@@ -<line>`).
    pub old_start: usize,
    /// The hunk as it appears in the patch (what git writes to a `.rej` file).
    pub text: String,
}

/// What happened to one file of the patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchFileStatus {
    /// Applied as it is.
    Applied,
    /// Applied by a three-way merge without conflicts.
    Merged,
    /// A three-way merge left conflicts; nothing can be committed.
    Conflicted,
    /// Some hunks do not apply.
    Rejected(Vec<RejectedHunk>),
    /// The file does not apply at all (it is missing, exists already or differs); git's message.
    Failed(String),
}

/// One file of the patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchFile {
    /// The path before (`None`: the patch creates the file).
    pub old_path: Option<String>,
    /// The path after (`None`: the patch deletes the file).
    pub path: Option<String>,
    /// What happened.
    pub status: PatchFileStatus,
}

/// What a patch does to a revision.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PatchReport {
    /// The files of the patch in patch order.
    pub files: Vec<PatchFile>,
    /// Warnings and notes of the applier (whitespace, offsets, fallbacks).
    pub messages: Vec<String>,
}

impl PatchReport {
    /// Whether every file applies completely.
    #[must_use]
    pub fn applies_cleanly(&self) -> bool {
        self.files
            .iter()
            .all(|f| matches!(f.status, PatchFileStatus::Applied | PatchFileStatus::Merged))
    }
}

/// A patch applied and committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Patched {
    /// The commit.
    pub committed: Committed,
    /// What happened per file; with `allow_partial` some may be rejected.
    pub report: PatchReport,
}

fn lossy(bytes: impl AsRef<[u8]>) -> String {
    String::from_utf8_lossy(bytes.as_ref()).into_owned()
}

fn options(patch: &Patch, reject: bool, cancel: &ferabido::Cancel) -> ferabido::ApplyOptions {
    let mut options = ferabido::ApplyOptions::new()
        .three_way(patch.three_way && !reject)
        .reject(reject)
        .cancel(cancel.clone());
    if let Some(strip) = patch.strip {
        options = options.strip(strip);
    }
    options
}

fn files_of(files: &[ferabido::AppliedFile]) -> Vec<PatchFile> {
    files
        .iter()
        .map(|f| PatchFile {
            old_path: f.old_path.as_ref().map(lossy),
            path: f.path.as_ref().map(lossy),
            status: match &f.result {
                ferabido::FileResult::Applied => PatchFileStatus::Applied,
                ferabido::FileResult::Merged => PatchFileStatus::Merged,
                ferabido::FileResult::Conflicted => PatchFileStatus::Conflicted,
                ferabido::FileResult::Rejected { hunks } => PatchFileStatus::Rejected(
                    hunks
                        .iter()
                        .map(|h| RejectedHunk {
                            number: h.number,
                            old_start: h.old_start,
                            text: lossy(&h.text),
                        })
                        .collect(),
                ),
                _ => PatchFileStatus::Applied,
            },
        })
        .collect()
}

fn messages(diagnostics: &[ferabido::Diagnostic]) -> Vec<String> {
    diagnostics.iter().map(|d| d.text.clone()).collect()
}

/// The result of applying to a tree: the new tree (when there is one) and the report.
struct Applied {
    tree: Option<ferabido::ObjectId>,
    report: PatchReport,
}

/// Applies `patch` to `base`. `reject`: hunks that do not apply are reported and the rest applied.
/// A patch that does not apply at all (without `reject`) has no tree; its report names the files.
fn apply(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    base: Option<&ferabido::ObjectId>,
    patch: &Patch,
    reject: bool,
) -> Result<Applied, WriteError> {
    match repo.apply_to_tree(base, &patch.bytes, &options(patch, reject, cancel)) {
        Ok(ferabido::TreeApplyOutcome::Applied {
            tree,
            files,
            warnings,
            ..
        }) => Ok(Applied {
            tree: Some(tree),
            report: PatchReport {
                files: files_of(&files),
                messages: messages(&warnings),
            },
        }),
        Ok(ferabido::TreeApplyOutcome::Rejected {
            tree,
            files,
            warnings,
            ..
        }) => Ok(Applied {
            tree: Some(tree),
            report: PatchReport {
                files: files_of(&files),
                messages: messages(&warnings),
            },
        }),
        Ok(ferabido::TreeApplyOutcome::Conflicted { files, warnings, .. }) => Ok(Applied {
            tree: None,
            report: PatchReport {
                files: files_of(&files),
                messages: messages(&warnings),
            },
        }),
        Ok(_) => Err(WriteError::Git(GitError::Library("unknown patch outcome".into()))),
        Err(ferabido::Error::Conflict {
            message,
            paths,
            diagnostics,
        }) => {
            let mut files: Vec<PatchFile> = paths
                .iter()
                .map(|p| PatchFile {
                    old_path: None,
                    path: Some(lossy(p)),
                    status: PatchFileStatus::Failed(message.clone()),
                })
                .collect();
            if files.is_empty() {
                files.push(PatchFile {
                    old_path: None,
                    path: None,
                    status: PatchFileStatus::Failed(message),
                });
            }
            Ok(Applied {
                tree: None,
                report: PatchReport {
                    files,
                    messages: messages(&diagnostics),
                },
            })
        }
        Err(ferabido::Error::InvalidArgument { message, .. } | ferabido::Error::Refused { message, .. }) => {
            Err(WriteError::PatchInvalid(message))
        }
        Err(e) => Err(e.into()),
    }
}

/// The report of a patch that does not apply cleanly: the strict attempt says the patch fails, a second one
/// with rejects says which hunks.
fn detailed_failure(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    base: Option<&ferabido::ObjectId>,
    patch: &Patch,
    strict: PatchReport,
) -> PatchReport {
    match apply(repo, cancel, base, patch, true) {
        Ok(detail) if !detail.report.applies_cleanly() => detail.report,
        _ => strict,
    }
}

impl RepoStorage {
    /// Applies a patch to a revision in memory and reports, per file, what applies and which hunks are
    /// rejected. Nothing is written to a reference (the objects of a result may be stored in the object
    /// database).
    ///
    /// # Errors
    /// [`WriteError::StartNotFound`] (the revision), [`WriteError::PatchInvalid`] (the patch cannot be
    /// read, or has whitespace errors the library refuses), [`WriteError::Git`].
    pub async fn check_patch(
        &self,
        id: impl Into<RepoKey>,
        request: CheckPatch,
        deadline: impl Into<Deadline>,
    ) -> Result<PatchReport, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "check_patch",
                deadline,
                move |repo, cancel| Ok(check(repo, cancel, &request)),
            )
            .await?
    }

    /// Applies a patch to a branch as one commit.
    ///
    /// # Errors
    /// As [`RepoStorage::commit_files`] for the branch, plus [`WriteError::PatchInvalid`] and
    /// [`WriteError::PatchFailed`] (hunks or files do not apply; nothing was written to the branch).
    pub async fn apply_patch(
        &self,
        id: impl Into<RepoKey>,
        request: ApplyPatch,
        deadline: impl Into<Deadline>,
    ) -> Result<Patched, WriteError> {
        let key = id.into();
        let signer = self.signer.clone();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "apply_patch",
                deadline,
                move |repo, cancel| Ok(patched(repo, cancel, &request, signer.as_ref())),
            )
            .await?
    }
}

fn check(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &CheckPatch,
) -> Result<PatchReport, WriteError> {
    let base = match &request.revision {
        None => None,
        Some(spec) => Some(
            rev::resolve(repo, spec)
                .map_err(|e| match e {
                    GitError::RevisionNotFound | GitError::AmbiguousRevision => WriteError::StartNotFound,
                    e => WriteError::Git(e),
                })?
                .tree
                .0,
        ),
    };
    Ok(apply(repo, cancel, base.as_ref(), &request.patch, true)?.report)
}

fn patched(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &ApplyPatch,
    signer: Option<&crate::signature::SignFn>,
) -> Result<Patched, WriteError> {
    let message = finish_message(&request.message, request.signoff.then_some(&request.committer));
    if message.is_empty() {
        return Err(WriteError::InvalidInput);
    }
    let target = Target {
        branch: &request.branch,
        new_branch: &request.new_branch,
        expected_tip: request.expected_tip.as_deref(),
        message: &message,
        author: &request.author,
        committer: &request.committer,
        allow_empty: request.allow_empty,
        signer,
    };
    let (made, report) = commit_onto(repo, cancel, &target, |base| {
        let tried = apply(repo, cancel, base, &request.patch, request.allow_partial)?;
        match tried.tree {
            Some(tree) if tried.report.applies_cleanly() || request.allow_partial => Ok((tree, tried.report)),
            _ => {
                let report = if request.allow_partial {
                    tried.report
                } else {
                    detailed_failure(repo, cancel, base, &request.patch, tried.report)
                };
                Err(WriteError::PatchFailed(report))
            }
        }
    })?;
    // What the commit changed, by the paths of the patch; the blob is what the new tree holds there.
    let mut files = Vec::new();
    for f in &report.files {
        let Some(path) = f.path.clone().or_else(|| f.old_path.clone()) else {
            continue;
        };
        if matches!(f.status, PatchFileStatus::Rejected(_))
            && f.old_path.is_none()
            && !path_exists(repo, &made.tree, &path)
        {
            continue;
        }
        let kind = match (&f.old_path, &f.path) {
            (None, Some(_)) => ChangeKind::Added,
            (Some(_), None) => ChangeKind::Deleted,
            (Some(old), Some(new)) if old != new => ChangeKind::Moved,
            _ => ChangeKind::Modified,
        };
        let blob = match locate(repo, &made.tree, &split_path(&path)?) {
            Ok(Located::Entry { id, .. }) if kind != ChangeKind::Deleted => Some(ObjectId::from_ferabido(id)),
            _ => None,
        };
        files.push(ChangedFile {
            path,
            kind,
            from: if kind == ChangeKind::Moved {
                f.old_path.clone()
            } else {
                None
            },
            blob,
        });
    }
    Ok(Patched {
        committed: Committed {
            commit: ObjectId::from_ferabido(made.commit),
            tree: ObjectId::from_ferabido(made.tree),
            parent: made.parent.map(ObjectId::from_ferabido),
            old_tip: made.old_tip.map(ObjectId::from_ferabido),
            branch: request.branch.clone(),
            created_branch: made.old_tip.is_none(),
            files,
        },
        report,
    })
}

fn path_exists(repo: &ferabido::Repository, tree: &ferabido::ObjectId, path: &str) -> bool {
    split_path(path)
        .ok()
        .is_some_and(|parts| matches!(locate(repo, tree, &parts), Ok(Located::Entry { .. })))
}
