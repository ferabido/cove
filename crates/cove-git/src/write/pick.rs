//! Cherry-pick and revert of one commit onto a branch (E11.31; docs/dev/pulls.md), built in memory with the
//! library's three-way tree merge: no work tree, no index. The result is a **new branch** that starts at the
//! tip of the target branch plus one commit; nothing existing moves, so there is no race to lose. A pick that
//! conflicts changes nothing and lists the paths.

use super::WriteError;
use super::commit::Identity;
use super::merge::conflicts_of;
use crate::executor::Deadline;
use crate::{ObjectId, RepoKey, RepoStorage};

/// What to do with the commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PickKind {
    /// Apply the changes the commit made (compared with its parent) on top of the branch.
    CherryPick,
    /// Apply the opposite of the changes the commit made.
    Revert,
}

/// A request for [`RepoStorage::pick_commit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickCommit {
    /// The commit (revision: a hexadecimal id or any name that resolves to a commit).
    pub commit: String,
    /// What to do with it.
    pub kind: PickKind,
    /// For a merge commit: the parent (from 1) the changes are measured against.
    pub mainline: Option<usize>,
    /// The branch the commit is applied on (short name); the new branch starts at its tip.
    pub onto_branch: String,
    /// The tip the caller based the decision on; a branch elsewhere is [`WriteError::TipChanged`].
    pub expected_onto: Option<String>,
    /// The new branch (short name); it must not exist.
    pub new_branch: String,
    /// The complete message of the new commit.
    pub message: String,
    /// The author and committer of the new commit.
    pub committer: Identity,
}

/// What a pick made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    /// The new commit, the tip of the new branch.
    pub commit: ObjectId,
    /// Its tree.
    pub tree: ObjectId,
    /// The tip of the target branch it is based on.
    pub base: ObjectId,
    /// The commit that was picked.
    pub picked: ObjectId,
    /// The parent count of the picked commit.
    pub parents: usize,
}

fn pick(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &PickCommit,
) -> Result<Picked, WriteError> {
    let onto_full = format!("refs/heads/{}", request.onto_branch);
    let new_full = format!("refs/heads/{}", request.new_branch);
    let tip = match repo.find_reference(&onto_full) {
        Ok(found) => found.and_then(|r| r.id).ok_or(WriteError::BranchNotFound)?,
        Err(ferabido::Error::InvalidRefName { .. }) => return Err(WriteError::InvalidName),
        Err(e) => return Err(e.into()),
    };
    if let Some(expected) = &request.expected_onto {
        let want = ferabido::ObjectId::from_hex(repo.object_format(), expected.as_bytes())
            .map_err(|_| WriteError::InvalidInput)?;
        if want != tip {
            return Err(WriteError::TipChanged {
                actual: Some(ObjectId::from_ferabido(tip)),
            });
        }
    }
    let id = repo
        .rev_parse(&request.commit)
        .map_err(|_| WriteError::StartNotFound)?;
    let commit = repo.find_commit(&id).map_err(|_| WriteError::StartNotFound)?;
    let parents = commit.parents.len();
    let mainline = match (parents, request.mainline) {
        (0, _) => return Err(WriteError::InvalidInput),
        (1, None) => None,
        (1, Some(_)) => return Err(WriteError::InvalidInput),
        (n, Some(m)) if (1..=n).contains(&m) => Some(m),
        _ => return Err(WriteError::InvalidInput),
    };
    crate::code::check_cancel(cancel)?;
    let (tree, conflicts) = match request.kind {
        PickKind::CherryPick => {
            let mut options = ferabido::PickTreeOptions::new().cancel(cancel.clone());
            if let Some(m) = mainline {
                options = options.mainline(m);
            }
            let picked = repo.cherry_pick_tree(&id, &tip, &options).map_err(|e| match e {
                ferabido::Error::InvalidArgument { .. } => WriteError::InvalidInput,
                e => e.into(),
            })?;
            (picked.tree, picked.conflicts)
        }
        PickKind::Revert => {
            // Undo the change from the parent to the commit: merge with the commit as the base and its
            // parent as "theirs".
            let parent = commit.parents[mainline.unwrap_or(1) - 1];
            let merged = repo.merge_trees(
                id,
                tip,
                parent,
                &ferabido::MergeOptions::new().cancel(cancel.clone()),
            )?;
            (merged.tree, merged.conflicts)
        }
    };
    if !conflicts.is_empty() {
        return Err(conflicts_of(&conflicts));
    }
    if tree == repo.find_commit(&tip)?.tree {
        return Err(WriteError::NothingToCommit);
    }
    let who = request.committer.to_ferabido();
    let message = super::finish_message(&request.message, None);
    let new = ferabido::NewCommit::new(tree, who.clone(), who, message).parent(tip);
    let created = repo.commit_tree(new).map_err(|e| match e {
        ferabido::Error::InvalidArgument { .. } => WriteError::InvalidInput,
        e => e.into(),
    })?;
    match repo
        .transaction()
        .message(format!("pick: {}", request.new_branch))
        .update(&new_full, created, ferabido::Expected::Absent)
        .commit()
    {
        Ok(()) => {}
        Err(ferabido::Error::Conflict { .. } | ferabido::Error::Locked { .. }) => {
            return Err(WriteError::BranchExists);
        }
        Err(ferabido::Error::InvalidRefName { .. }) => return Err(WriteError::InvalidName),
        Err(e) => return Err(e.into()),
    }
    Ok(Picked {
        commit: ObjectId::from_ferabido(created),
        tree: ObjectId::from_ferabido(tree),
        base: ObjectId::from_ferabido(tip),
        picked: ObjectId::from_ferabido(id),
        parents,
    })
}

impl RepoStorage {
    /// Cherry-picks or reverts one commit onto the tip of a branch and stores the result as a **new
    /// branch**: one commit on top of the tip, written in memory. Nothing is changed when an error is
    /// returned (objects written stay unreferenced).
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`] (the target), [`WriteError::TipChanged`], [`WriteError::StartNotFound`]
    /// (the commit), [`WriteError::InvalidInput`] (a root commit, a merge commit without or a plain commit
    /// with a mainline), [`WriteError::MergeConflicts`], [`WriteError::NothingToCommit`] (the change is in the
    /// branch already or absent from it), [`WriteError::BranchExists`], [`WriteError::InvalidName`] and
    /// [`WriteError::Git`].
    pub async fn pick_commit(
        &self,
        id: impl Into<RepoKey>,
        request: PickCommit,
        deadline: impl Into<Deadline>,
    ) -> Result<Picked, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "pick_commit",
                deadline,
                move |repo, cancel| Ok(pick(repo, cancel, &request)),
            )
            .await?
    }
}
