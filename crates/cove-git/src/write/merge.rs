//! Merging a branch into another (E11.4; docs/dev/pulls.md): the four styles of a pull request, built with
//! the library's in-memory tree merge, `commit_tree` and the in-memory picks (`replay`). No work tree, no
//! index, no temporary clone. The base branch (and, when asked, the deletion of the head branch) moves in
//! **one** reference transaction whose expected old values are the tips the merge was built on, so a
//! concurrent push makes the merge fail cleanly and changes nothing.

use super::commit::Identity;
use super::{MAX_REBASE_COMMITS, WriteError};
use crate::code::{check_cancel, lossy};
use crate::executor::Deadline;
use crate::{ObjectId, RepoKey, RepoStorage};

/// How the head of a pull request goes into the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MergeStyle {
    /// A merge commit with the base tip and the head tip as parents.
    Merge,
    /// One commit on top of the base tip with the combined changes of the head.
    Squash,
    /// The commits of the head replayed on top of the base tip (new commits, same authors), then the base
    /// moves to the last one.
    Rebase,
    /// The base moves to the head tip; only possible when the base tip is an ancestor of the head.
    FastForwardOnly,
}

/// A request for [`RepoStorage::merge_branches`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeBranches {
    /// The base branch (short name): the branch that moves.
    pub base_branch: String,
    /// The head branch (short name).
    pub head_branch: String,
    /// The complete name of the reference the head is read from, when it is not `refs/heads/<head_branch>`
    /// (the head of a pull request from a fork: `refs/pull/<n>/head`). Never deleted by `delete_head`.
    pub head_ref: Option<String>,
    /// The style.
    pub style: MergeStyle,
    /// The base tip the caller based the decision on; a base elsewhere is [`WriteError::TipChanged`].
    pub expected_base: Option<String>,
    /// The head tip the caller based the decision on; a head elsewhere is [`WriteError::HeadChanged`].
    pub expected_head: Option<String>,
    /// The complete message of the merge commit or the squash commit (used as given; ignored by the other
    /// styles).
    pub message: String,
    /// The author of the squash commit (the other styles do not need one).
    pub author: Identity,
    /// The committer of everything that is written (the merger).
    pub committer: Identity,
    /// Delete the head branch in the same transaction (with its tip as expected value).
    pub delete_head: bool,
}

/// How [`RepoStorage::update_branch`] brings the head up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpdateMethod {
    /// A merge commit on the head with the head tip and the base tip as parents (a fast-forward when the
    /// head is an ancestor of the base).
    Merge,
    /// The commits of the head replayed on the base tip; the head branch is rewritten.
    Rebase,
}

/// A request for [`RepoStorage::update_branch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateBranch {
    /// The base branch (short name): where the news come from; it does not move.
    pub base_branch: String,
    /// The head branch (short name): the branch that moves.
    pub head_branch: String,
    /// The method.
    pub method: UpdateMethod,
    /// The head tip the caller based the decision on; a head elsewhere is [`WriteError::HeadChanged`].
    pub expected_head: Option<String>,
    /// The complete message of the merge commit (ignored by a rebase).
    pub message: String,
    /// The author and committer of everything that is written.
    pub committer: Identity,
}

/// What an update of a branch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchUpdated {
    /// The tip of the head branch now.
    pub commit: ObjectId,
    /// The head tip before.
    pub old_head: ObjectId,
    /// The base tip it was brought up to.
    pub base: ObjectId,
}

/// What a merge did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// The tip of the base branch now.
    pub commit: ObjectId,
    /// Its tree.
    pub tree: ObjectId,
    /// The base tip before.
    pub old_base: ObjectId,
    /// The head tip that was merged.
    pub head: ObjectId,
    /// The base branch moved (false: a rebase whose commits were all in the base already).
    pub moved: bool,
    /// The head branch was deleted.
    pub head_deleted: bool,
}

fn read(repo: &ferabido::Repository, full: &str) -> Result<Option<ferabido::ObjectId>, WriteError> {
    match repo.find_reference(full) {
        Ok(found) => Ok(found.and_then(|r| r.id)),
        Err(ferabido::Error::InvalidRefName { .. }) => Err(WriteError::InvalidName),
        Err(e) => Err(e.into()),
    }
}

fn parse(repo: &ferabido::Repository, hex: &str) -> Result<ferabido::ObjectId, WriteError> {
    ferabido::ObjectId::from_hex(repo.object_format(), hex.as_bytes()).map_err(|_| WriteError::InvalidInput)
}

pub(super) fn conflicts_of(conflicts: &[ferabido::MergeConflict]) -> WriteError {
    let mut paths: Vec<String> = conflicts.iter().map(|c| lossy(&c.path)).collect();
    paths.sort();
    paths.dedup();
    let total = paths.len();
    paths.truncate(crate::pulls::MAX_CONFLICT_PATHS);
    WriteError::MergeConflicts { paths, total }
}

/// Replays the commits of `base..head` (oldest first) on `base`; the last one is the new tip (`base`
/// itself when there is nothing to replay or all commits turn out empty).
fn replay_onto(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    base: &ferabido::ObjectId,
    head: &ferabido::ObjectId,
    committer: ferabido::Signature,
) -> Result<ferabido::ObjectId, WriteError> {
    let range = format!("{base}..{head}");
    let mut commits = Vec::new();
    let log = repo.log(
        ferabido::LogOptions::new()
            .rev(&range)
            .reverse(true)
            .max_count(MAX_REBASE_COMMITS + 1)
            .cancel(cancel.clone()),
    )?;
    for commit in log {
        let commit = commit?;
        if commit.parents.len() > 1 {
            return Err(WriteError::RebaseNotPossible);
        }
        commits.push(commit.id);
    }
    if commits.len() > MAX_REBASE_COMMITS {
        return Err(WriteError::TooManyCommits);
    }
    let outcome = repo
        .replay(
            &commits,
            base,
            &ferabido::ReplayOptions::new(committer).cancel(cancel.clone()),
        )
        .map_err(|e| match e {
            ferabido::Error::InvalidArgument { .. } => WriteError::InvalidInput,
            e => e.into(),
        })?;
    if let Some(conflict) = outcome.conflict {
        return Err(conflicts_of(&conflict.conflicts));
    }
    Ok(outcome.tip)
}

fn merge(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &MergeBranches,
    signer: Option<&crate::signature::SignFn>,
) -> Result<Merged, WriteError> {
    let base_full = format!("refs/heads/{}", request.base_branch);
    let head_full = request
        .head_ref
        .clone()
        .unwrap_or_else(|| format!("refs/heads/{}", request.head_branch));
    let base = read(repo, &base_full)?.ok_or(WriteError::BranchNotFound)?;
    let head = read(repo, &head_full)?.ok_or(WriteError::HeadNotFound)?;
    if let Some(expected) = &request.expected_base
        && parse(repo, expected)? != base
    {
        return Err(WriteError::TipChanged {
            actual: Some(ObjectId::from_ferabido(base)),
        });
    }
    if let Some(expected) = &request.expected_head
        && parse(repo, expected)? != head
    {
        return Err(WriteError::HeadChanged {
            actual: Some(ObjectId::from_ferabido(head)),
        });
    }
    if request.delete_head
        && repo
            .head()?
            .branch()
            .is_some_and(|name| name.as_ref() as &[u8] == head_full.as_bytes())
    {
        return Err(WriteError::IsHead);
    }
    if repo.is_ancestor(&head, &base)? {
        return Err(WriteError::NothingToMerge);
    }
    let Some(merge_base) = repo.merge_base(&base, &head)? else {
        return Err(WriteError::Unrelated);
    };
    check_cancel(cancel)?;
    let committer = request.committer.to_ferabido();

    let (new_tip, tree) = match request.style {
        MergeStyle::FastForwardOnly => {
            if !repo.is_ancestor(&base, &head)? {
                return Err(WriteError::NotFastForward);
            }
            (head, repo.find_commit(&head)?.tree)
        }
        MergeStyle::Merge | MergeStyle::Squash => {
            let merged = repo.merge_trees(
                merge_base,
                base,
                head,
                &ferabido::MergeOptions::new().cancel(cancel.clone()),
            )?;
            if !merged.conflicts.is_empty() {
                return Err(conflicts_of(&merged.conflicts));
            }
            let message = super::finish_message(&request.message, None);
            let new = if request.style == MergeStyle::Merge {
                ferabido::NewCommit::new(merged.tree, committer.clone(), committer, message)
                    .parent(base)
                    .parent(head)
            } else {
                ferabido::NewCommit::new(merged.tree, request.author.to_ferabido(), committer, message)
                    .parent(base)
            };
            let new = crate::signature::sign_new(new, signer);
            let id = repo.commit_tree(new).map_err(|e| match e {
                ferabido::Error::InvalidArgument { .. } => WriteError::InvalidInput,
                e => e.into(),
            })?;
            (id, merged.tree)
        }
        MergeStyle::Rebase => {
            let tip = replay_onto(repo, cancel, &base, &head, committer)?;
            (tip, repo.find_commit(&tip)?.tree)
        }
    };

    let moved = new_tip != base;
    let mut transaction = repo.transaction().message(format!(
        "pull request: merge {} into {}",
        request.head_branch, request.base_branch
    ));
    if moved {
        transaction = transaction.update(&base_full, new_tip, ferabido::Expected::Value(base));
    }
    if request.delete_head {
        transaction = transaction.delete(&head_full, ferabido::Expected::Value(head));
    }
    if moved || request.delete_head {
        match transaction.commit() {
            Ok(()) => {}
            Err(ferabido::Error::Conflict { .. } | ferabido::Error::Locked { .. }) => {
                // Someone moved a branch between reading and writing: say which one.
                let base_now = read(repo, &base_full)?;
                if base_now != Some(base) {
                    return Err(WriteError::TipChanged {
                        actual: base_now.map(ObjectId::from_ferabido),
                    });
                }
                let head_now = read(repo, &head_full)?;
                return Err(WriteError::HeadChanged {
                    actual: head_now.map(ObjectId::from_ferabido),
                });
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Merged {
        commit: ObjectId::from_ferabido(new_tip),
        tree: ObjectId::from_ferabido(tree),
        old_base: ObjectId::from_ferabido(base),
        head: ObjectId::from_ferabido(head),
        moved,
        head_deleted: request.delete_head,
    })
}

fn update(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &UpdateBranch,
    signer: Option<&crate::signature::SignFn>,
) -> Result<BranchUpdated, WriteError> {
    let base_full = format!("refs/heads/{}", request.base_branch);
    let head_full = format!("refs/heads/{}", request.head_branch);
    let base = read(repo, &base_full)?.ok_or(WriteError::BranchNotFound)?;
    let head = read(repo, &head_full)?.ok_or(WriteError::HeadNotFound)?;
    if let Some(expected) = &request.expected_head
        && parse(repo, expected)? != head
    {
        return Err(WriteError::HeadChanged {
            actual: Some(ObjectId::from_ferabido(head)),
        });
    }
    if repo.is_ancestor(&base, &head)? {
        return Err(WriteError::NothingToMerge);
    }
    let Some(merge_base) = repo.merge_base(&base, &head)? else {
        return Err(WriteError::Unrelated);
    };
    check_cancel(cancel)?;
    let who = request.committer.to_ferabido();
    let new_tip = if merge_base == head {
        // The head is behind: it only moves forward.
        base
    } else {
        match request.method {
            UpdateMethod::Merge => {
                // Ours is the head: its side wins ties of position, the base is what comes in.
                let merged = repo.merge_trees(
                    merge_base,
                    head,
                    base,
                    &ferabido::MergeOptions::new().cancel(cancel.clone()),
                )?;
                if !merged.conflicts.is_empty() {
                    return Err(conflicts_of(&merged.conflicts));
                }
                let message = super::finish_message(&request.message, None);
                let new = ferabido::NewCommit::new(merged.tree, who.clone(), who, message)
                    .parent(head)
                    .parent(base);
                let new = crate::signature::sign_new(new, signer);
                repo.commit_tree(new).map_err(|e| match e {
                    ferabido::Error::InvalidArgument { .. } => WriteError::InvalidInput,
                    e => e.into(),
                })?
            }
            UpdateMethod::Rebase => replay_onto(repo, cancel, &base, &head, who)?,
        }
    };
    let transaction = repo
        .transaction()
        .message(format!(
            "pull request: update {} from {}",
            request.head_branch, request.base_branch
        ))
        .update(&head_full, new_tip, ferabido::Expected::Value(head));
    match transaction.commit() {
        Ok(()) => {}
        Err(ferabido::Error::Conflict { .. } | ferabido::Error::Locked { .. }) => {
            return Err(WriteError::HeadChanged {
                actual: read(repo, &head_full)?.map(ObjectId::from_ferabido),
            });
        }
        Err(e) => return Err(e.into()),
    }
    Ok(BranchUpdated {
        commit: ObjectId::from_ferabido(new_tip),
        old_head: ObjectId::from_ferabido(head),
        base: ObjectId::from_ferabido(base),
    })
}

impl RepoStorage {
    /// Brings the head branch up to date with the base branch by a merge commit or by replaying the head's
    /// commits on the base ([`UpdateMethod`]) and moves the head in one reference transaction whose expected
    /// old value is the tip the work was built on. The base does not move. Nothing is changed when an error
    /// is returned.
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`] (base), [`WriteError::HeadNotFound`], [`WriteError::HeadChanged`],
    /// [`WriteError::NothingToMerge`] (the base is in the head already), [`WriteError::Unrelated`],
    /// [`WriteError::MergeConflicts`], [`WriteError::RebaseNotPossible`], [`WriteError::TooManyCommits`],
    /// [`WriteError::InvalidInput`] and [`WriteError::Git`].
    pub async fn update_branch(
        &self,
        id: impl Into<RepoKey>,
        request: UpdateBranch,
        deadline: impl Into<Deadline>,
    ) -> Result<BranchUpdated, WriteError> {
        let key = id.into();
        let signer = self.signer.clone();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "update_branch",
                deadline,
                move |repo, cancel| Ok(update(repo, cancel, &request, signer.as_ref())),
            )
            .await?
    }

    /// Merges the head branch into the base branch in one of the four [`MergeStyle`]s and moves the base
    /// (and, when asked, deletes the head) in one reference transaction whose expected old values are the
    /// tips the merge was built on. Nothing is changed when an error is returned (objects the merge wrote
    /// stay unreferenced).
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`] (base), [`WriteError::HeadNotFound`], [`WriteError::TipChanged`] (the
    /// base is not at `expected_base`, or moved meanwhile), [`WriteError::HeadChanged`],
    /// [`WriteError::MergeConflicts`], [`WriteError::NothingToMerge`], [`WriteError::Unrelated`],
    /// [`WriteError::NotFastForward`], [`WriteError::RebaseNotPossible`], [`WriteError::TooManyCommits`],
    /// [`WriteError::IsHead`] (the head branch is the one `HEAD` points at and deletion was asked),
    /// [`WriteError::InvalidInput`] and [`WriteError::Git`].
    pub async fn merge_branches(
        &self,
        id: impl Into<RepoKey>,
        request: MergeBranches,
        deadline: impl Into<Deadline>,
    ) -> Result<Merged, WriteError> {
        let key = id.into();
        let signer = self.signer.clone();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "merge_branches",
                deadline,
                move |repo, cancel| Ok(merge(repo, cancel, &request, signer.as_ref())),
            )
            .await?
    }
}
