//! Branches and tags (E07.9): create, rename and delete branches, create lightweight and annotated tags,
//! delete tags. Every change is a reference transaction with an expected old value, so a concurrent update
//! fails cleanly instead of being overwritten.

use crate::code::rev;
use crate::executor::Deadline;
use crate::write::{Identity, WriteError};
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// What a reference operation changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefChanged {
    /// The full reference name (`refs/heads/main`).
    pub reference: String,
    /// What it held before; `None` when it was created.
    pub old: Option<ObjectId>,
    /// What it holds now; `None` when it was deleted.
    pub new: Option<ObjectId>,
    /// The commit the reference leads to (an annotated tag is peeled); for a deleted reference the commit
    /// it led to, when that is known.
    pub commit: Option<ObjectId>,
}

/// Creates a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateBranch {
    /// The short name.
    pub name: String,
    /// The revision it starts at (branch, tag, commit id).
    pub start: String,
}

/// Renames a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameBranch {
    /// The short old name.
    pub from: String,
    /// The short new name.
    pub to: String,
    /// The tip the caller read (hexadecimal commit id); a branch elsewhere is [`WriteError::TipChanged`].
    pub expected: Option<String>,
    /// Make `HEAD` follow when it points at the old name (the default branch).
    pub move_head: bool,
}

/// Deletes a branch or a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteRef {
    /// The short name.
    pub name: String,
    /// What the reference held when the caller read it (hexadecimal object id: the tip of a branch, the
    /// tag object of an annotated tag or the commit of a lightweight one).
    pub expected: Option<String>,
}

/// The tag object of an annotated tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Annotation {
    /// The message.
    pub message: String,
    /// The tagger, with the time.
    pub tagger: Identity,
}

/// Creates a tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateTag {
    /// The short name.
    pub name: String,
    /// The revision it points at (resolved to a commit).
    pub target: String,
    /// `Some`: an annotated tag; `None`: a lightweight one.
    pub annotation: Option<Annotation>,
}

fn read_ref(repo: &ferabido::Repository, full: &str) -> Result<Option<ferabido::ObjectId>, WriteError> {
    match repo.find_reference(full) {
        Ok(found) => Ok(found.and_then(|r| r.id)),
        Err(ferabido::Error::InvalidRefName { .. }) => Err(WriteError::InvalidName),
        Err(e) => Err(e.into()),
    }
}

fn parse(repo: &ferabido::Repository, hex: &str) -> Result<ferabido::ObjectId, WriteError> {
    ferabido::ObjectId::from_hex(repo.object_format(), hex.as_bytes()).map_err(|_| WriteError::InvalidInput)
}

fn resolve(repo: &ferabido::Repository, spec: &str) -> Result<ferabido::ObjectId, WriteError> {
    rev::resolve(repo, spec).map(|r| r.commit.0).map_err(|e| match e {
        GitError::RevisionNotFound | GitError::AmbiguousRevision => WriteError::StartNotFound,
        e => WriteError::Git(e),
    })
}

fn is_lost_race(error: &ferabido::Error) -> bool {
    matches!(
        error,
        ferabido::Error::Conflict { .. } | ferabido::Error::Locked { .. }
    )
}

/// The commit a tag object or commit id leads to.
fn peel_commit(repo: &ferabido::Repository, id: ferabido::ObjectId) -> Option<ferabido::ObjectId> {
    let mut id = id;
    for _ in 0..16 {
        match repo.find_object(&id).ok()?.kind {
            ferabido::ObjectKind::Commit => return Some(id),
            ferabido::ObjectKind::Tag => id = repo.find_tag(&id).ok()?.target,
            _ => return None,
        }
    }
    None
}

impl RepoStorage {
    /// Creates branch `request.name` at `request.start` (a transaction that requires the branch not to
    /// exist).
    ///
    /// # Errors
    /// [`WriteError::BranchExists`], [`WriteError::StartNotFound`], [`WriteError::InvalidName`],
    /// [`WriteError::NameConflict`] (a branch `a` exists and `a/b` is asked for, or the other way round),
    /// [`WriteError::Git`].
    pub async fn create_branch(
        &self,
        id: impl Into<RepoKey>,
        request: CreateBranch,
        deadline: impl Into<Deadline>,
    ) -> Result<RefChanged, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "create_branch",
                deadline,
                move |repo, _cancel| Ok(create_branch(repo, &request)),
            )
            .await?
    }

    /// Renames a branch in one transaction (the new name is created, the old one deleted, and `HEAD`
    /// follows when asked), with the old tip as expected value.
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`], [`WriteError::BranchExists`] (the new name is taken),
    /// [`WriteError::TipChanged`], [`WriteError::InvalidName`], [`WriteError::NameConflict`],
    /// [`WriteError::Git`].
    pub async fn rename_branch(
        &self,
        id: impl Into<RepoKey>,
        request: RenameBranch,
        deadline: impl Into<Deadline>,
    ) -> Result<RefChanged, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "rename_branch",
                deadline,
                move |repo, _cancel| Ok(rename_branch(repo, &request)),
            )
            .await?
    }

    /// Deletes a branch with its tip as expected value. The branch `HEAD` points at is never deleted.
    ///
    /// # Errors
    /// [`WriteError::BranchNotFound`], [`WriteError::TipChanged`], [`WriteError::IsHead`],
    /// [`WriteError::Git`].
    pub async fn delete_branch(
        &self,
        id: impl Into<RepoKey>,
        request: DeleteRef,
        deadline: impl Into<Deadline>,
    ) -> Result<RefChanged, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "delete_branch",
                deadline,
                move |repo, _cancel| Ok(delete_ref(repo, &request, true)),
            )
            .await?
    }

    /// Creates a lightweight or an annotated tag; it must not exist.
    ///
    /// # Errors
    /// [`WriteError::TagExists`], [`WriteError::StartNotFound`], [`WriteError::InvalidName`],
    /// [`WriteError::InvalidInput`] (an empty message or a bad tagger), [`WriteError::NameConflict`],
    /// [`WriteError::Git`].
    pub async fn create_tag(
        &self,
        id: impl Into<RepoKey>,
        request: CreateTag,
        deadline: impl Into<Deadline>,
    ) -> Result<RefChanged, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "create_tag",
                deadline,
                move |repo, _cancel| Ok(create_tag(repo, &request)),
            )
            .await?
    }

    /// Deletes a tag with what it holds as expected value.
    ///
    /// # Errors
    /// [`WriteError::TagNotFound`], [`WriteError::TipChanged`], [`WriteError::Git`].
    pub async fn delete_tag(
        &self,
        id: impl Into<RepoKey>,
        request: DeleteRef,
        deadline: impl Into<Deadline>,
    ) -> Result<RefChanged, WriteError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "delete_tag",
                deadline,
                move |repo, _cancel| Ok(delete_ref(repo, &request, false)),
            )
            .await?
    }
}

fn create_branch(repo: &ferabido::Repository, request: &CreateBranch) -> Result<RefChanged, WriteError> {
    let full = format!("refs/heads/{}", request.name);
    let commit = resolve(repo, &request.start)?;
    if read_ref(repo, &full)?.is_some() {
        return Err(WriteError::BranchExists);
    }
    match repo
        .transaction()
        .create(&full, commit)
        .message(format!("branch: Created from {}", request.start))
        .commit()
    {
        Ok(()) => Ok(RefChanged {
            reference: full,
            old: None,
            new: Some(ObjectId::from_ferabido(commit)),
            commit: Some(ObjectId::from_ferabido(commit)),
        }),
        Err(e) if is_lost_race(&e) => Err(if read_ref(repo, &full)?.is_some() {
            WriteError::BranchExists
        } else {
            WriteError::NameConflict
        }),
        Err(e) => Err(e.into()),
    }
}

fn rename_branch(repo: &ferabido::Repository, request: &RenameBranch) -> Result<RefChanged, WriteError> {
    let old_full = format!("refs/heads/{}", request.from);
    let new_full = format!("refs/heads/{}", request.to);
    let tip = read_ref(repo, &old_full)?.ok_or(WriteError::BranchNotFound)?;
    if let Some(expected) = &request.expected
        && parse(repo, expected)? != tip
    {
        return Err(WriteError::TipChanged {
            actual: Some(ObjectId::from_ferabido(tip)),
        });
    }
    if read_ref(repo, &new_full)?.is_some() {
        return Err(WriteError::BranchExists);
    }
    let head_here = repo
        .head()?
        .branch()
        .is_some_and(|name| name.as_ref() as &[u8] == old_full.as_bytes());
    let message = format!("branch: renamed {old_full} to {new_full}");
    let result = if head_here && request.move_head {
        // One transaction cannot both move `HEAD` and delete the branch it points at (the library refuses
        // two updates for one reference), so: create the new branch and point `HEAD` at it, then delete the
        // old one; if that fails, undo the first step.
        repo.transaction()
            .create(&new_full, tip)
            .symbolic("HEAD", &new_full)
            .message(&message)
            .commit()
            .and_then(|()| {
                repo.transaction()
                    .delete(&old_full, ferabido::Expected::Value(tip))
                    .message(&message)
                    .commit()
                    .inspect_err(|_| {
                        let _ = repo
                            .transaction()
                            .symbolic("HEAD", &old_full)
                            .delete(&new_full, ferabido::Expected::Value(tip))
                            .message("branch: rename undone")
                            .commit();
                    })
            })
    } else {
        repo.transaction()
            .create(&new_full, tip)
            .delete(&old_full, ferabido::Expected::Value(tip))
            .message(&message)
            .commit()
    };
    match result {
        Ok(()) => Ok(RefChanged {
            reference: new_full,
            old: Some(ObjectId::from_ferabido(tip)),
            new: Some(ObjectId::from_ferabido(tip)),
            commit: Some(ObjectId::from_ferabido(tip)),
        }),
        Err(e) if is_lost_race(&e) => {
            let now = read_ref(repo, &old_full)?;
            if now != Some(tip) {
                Err(WriteError::TipChanged {
                    actual: now.map(ObjectId::from_ferabido),
                })
            } else if read_ref(repo, &new_full)?.is_some() {
                Err(WriteError::BranchExists)
            } else {
                Err(WriteError::NameConflict)
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// Deletes a branch (`branch`) or a tag.
fn delete_ref(
    repo: &ferabido::Repository,
    request: &DeleteRef,
    branch: bool,
) -> Result<RefChanged, WriteError> {
    let full = if branch {
        format!("refs/heads/{}", request.name)
    } else {
        format!("refs/tags/{}", request.name)
    };
    let missing = || {
        if branch {
            WriteError::BranchNotFound
        } else {
            WriteError::TagNotFound
        }
    };
    let held = read_ref(repo, &full)?.ok_or_else(missing)?;
    if let Some(expected) = &request.expected
        && parse(repo, expected)? != held
    {
        return Err(WriteError::TipChanged {
            actual: Some(ObjectId::from_ferabido(held)),
        });
    }
    if branch
        && repo
            .head()?
            .branch()
            .is_some_and(|name| name.as_ref() as &[u8] == full.as_bytes())
    {
        return Err(WriteError::IsHead);
    }
    match repo
        .transaction()
        .delete(&full, ferabido::Expected::Value(held))
        .message(if branch { "branch: deleted" } else { "tag: deleted" })
        .commit()
    {
        Ok(()) => Ok(RefChanged {
            reference: full,
            old: Some(ObjectId::from_ferabido(held)),
            new: None,
            commit: peel_commit(repo, held).map(ObjectId::from_ferabido),
        }),
        Err(e) if is_lost_race(&e) => {
            let now = read_ref(repo, &full)?;
            if now.is_none() {
                Err(missing())
            } else {
                Err(WriteError::TipChanged {
                    actual: now.map(ObjectId::from_ferabido),
                })
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn create_tag(repo: &ferabido::Repository, request: &CreateTag) -> Result<RefChanged, WriteError> {
    let full = format!("refs/tags/{}", request.name);
    let commit = resolve(repo, &request.target)?;
    if read_ref(repo, &full)?.is_some() {
        return Err(WriteError::TagExists);
    }
    let held = match &request.annotation {
        None => {
            match repo
                .transaction()
                .create(&full, commit)
                .message("tag: lightweight")
                .commit()
            {
                Ok(()) => commit,
                Err(e) if is_lost_race(&e) => {
                    return Err(if read_ref(repo, &full)?.is_some() {
                        WriteError::TagExists
                    } else {
                        WriteError::NameConflict
                    });
                }
                Err(e) => return Err(e.into()),
            }
        }
        Some(note) => {
            if note.message.trim().is_empty() {
                return Err(WriteError::InvalidInput);
            }
            // The tagger is the committer of a handle that carries the identity in its environment.
            let tagger = ferabido::OpenOptions::isolated()
                .env_var("GIT_COMMITTER_NAME", &note.tagger.name)
                .env_var("GIT_COMMITTER_EMAIL", &note.tagger.email)
                .env_var(
                    "GIT_COMMITTER_DATE",
                    format!(
                        "{} {}{:02}{:02}",
                        note.tagger.seconds,
                        if note.tagger.offset_minutes < 0 { '-' } else { '+' },
                        note.tagger.offset_minutes.abs() / 60,
                        note.tagger.offset_minutes.abs() % 60
                    ),
                )
                .open(repo.git_dir())?;
            match tagger.create_tag(
                &request.name,
                commit.to_hex(),
                ferabido::TagOptions::new().message(note.message.as_str()),
            ) {
                Ok(id) => id,
                Err(ferabido::Error::Conflict { .. } | ferabido::Error::Locked { .. }) => {
                    return Err(if read_ref(repo, &full)?.is_some() {
                        WriteError::TagExists
                    } else {
                        WriteError::NameConflict
                    });
                }
                Err(
                    ferabido::Error::Config { .. }
                    | ferabido::Error::InvalidArgument { .. }
                    | ferabido::Error::NoName { .. },
                ) => {
                    return Err(WriteError::InvalidInput);
                }
                Err(e) => return Err(e.into()),
            }
        }
    };
    Ok(RefChanged {
        reference: full,
        old: None,
        new: Some(ObjectId::from_ferabido(held)),
        commit: Some(ObjectId::from_ferabido(commit)),
    })
}
