//! Git side of pull requests (E11.1, E11.3; docs/dev/pulls.md): keeping `refs/pull/<n>/head`, looking at
//! the two branches of a pull request, and the in-memory merge check. Typed operations on
//! [`RepoStorage`]; nothing touches a work tree, an index or a temporary clone (the
//! merge check writes the merged blobs and trees it builds into the object store, as the library's
//! `merge_trees` does, and moves no reference).

use crate::code::{check_cancel, lossy};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// The most conflicting paths a [`MergeCheck`] lists.
pub const MAX_CONFLICT_PATHS: usize = 1_000;

/// The most commits of the base's first-parent history [`RepoStorage::sync_pull`] looks at to find the commit
/// that merged a head.
pub const MAX_CONTAINING_WALK: usize = 5_000;

/// The reference of a pull request's head, `refs/pull/<number>/head`.
#[must_use]
pub fn pull_head_ref(number: i64) -> String {
    format!("refs/pull/{number}/head")
}

/// Where the head of a pull request comes from ([`SyncPull::head_source`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HeadSource {
    /// The head branch of this repository.
    #[default]
    Branch,
    /// The head lives in another repository (a fork) and was brought in already
    /// ([`RepoStorage::import_branch`]): this is its tip, `None` when the branch is gone. The reference
    /// `refs/pull/<n>/head` is the only name the tip has in this repository.
    Imported(Option<String>),
}

/// What to look at for one pull request ([`RepoStorage::sync_pull`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPull {
    /// The number of the pull request.
    pub number: i64,
    /// The head branch (short name).
    pub head_branch: String,
    /// Where the head tip is read from.
    pub head_source: HeadSource,
    /// The base branch (short name).
    pub base_branch: String,
    /// The head tip tracked so far (hexadecimal).
    pub tracked_head: String,
    /// The base tip tracked so far (hexadecimal).
    pub tracked_base: String,
}

/// What [`RepoStorage::sync_pull`] found, after `refs/pull/<n>/head` follows the head branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullSync {
    /// The head branch tip now; `None`: the branch does not exist.
    pub head: Option<ObjectId>,
    /// The base branch tip now; `None`: the branch does not exist.
    pub base: Option<ObjectId>,
    /// The merge base of the two tips; `None`: unrelated histories, or a branch is missing.
    pub merge_base: Option<ObjectId>,
    /// The head is reachable from the base (everything of the pull request is in the base).
    pub head_in_base: bool,
    /// When `head_in_base`: the oldest commit of the base's first-parent history that contains the head (the
    /// merge commit of a merge, the head itself after a fast-forward). `None`: not merged, or the history
    /// is longer than [`MAX_CONTAINING_WALK`] commits and the answer would be a guess.
    pub merged_in: Option<ObjectId>,
    /// The head moved and the tracked head is not an ancestor of the new one (or is not known any more).
    pub force_pushed: bool,
    /// How many commits the new head has that the tracked one did not (for a force push: the commits of
    /// the new head that the base does not have).
    pub new_commits: u64,
}

/// The outcome of the in-memory merge of a pull request ([`RepoStorage::check_merge`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeCheck {
    /// The merge base used; `None`: unrelated histories.
    pub merge_base: Option<ObjectId>,
    /// The head is reachable from the base: nothing is left to merge.
    pub already_merged: bool,
    /// The conflicting paths (at most [`MAX_CONFLICT_PATHS`], lossy UTF-8, sorted).
    pub conflicts: Vec<String>,
    /// The number of conflicting paths.
    pub conflict_total: usize,
}

fn read_branch(repo: &ferabido::Repository, name: &str) -> Result<Option<ferabido::ObjectId>, GitError> {
    match repo.find_reference(format!("refs/heads/{name}")) {
        Ok(found) => Ok(found.and_then(|r| r.id)),
        Err(ferabido::Error::InvalidRefName { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn parse(repo: &ferabido::Repository, hex: &str) -> Option<ferabido::ObjectId> {
    ferabido::ObjectId::from_hex(repo.object_format(), hex.as_bytes()).ok()
}

fn has_commit(repo: &ferabido::Repository, id: &ferabido::ObjectId) -> bool {
    repo.find_commit(id).is_ok()
}

/// The oldest commit on the first-parent history of `base` that contains `head`. Containing is monotone
/// along that chain (a commit that contains the head is contained in every later one), so a bisection finds it.
fn containing_commit(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    head: &ferabido::ObjectId,
    base: &ferabido::ObjectId,
) -> Result<Option<ObjectId>, GitError> {
    let mut chain = Vec::new();
    let log = repo.log(
        ferabido::LogOptions::new()
            .rev(base.to_hex())
            .first_parent(true)
            .max_count(MAX_CONTAINING_WALK)
            .cancel(cancel.clone()),
    )?;
    for commit in log {
        chain.push(commit?.id);
    }
    if chain.is_empty() {
        return Ok(None);
    }
    let (mut lo, mut hi) = (0, chain.len() - 1);
    while lo < hi {
        check_cancel(cancel)?;
        let mid = (lo + hi).div_ceil(2);
        if repo.is_ancestor(head, &chain[mid])? {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if chain.len() == MAX_CONTAINING_WALK && lo == chain.len() - 1 {
        return Ok(None);
    }
    Ok(Some(ObjectId::from_ferabido(chain[lo])))
}

impl RepoStorage {
    /// Looks at the branches of a pull request and moves `refs/pull/<number>/head` to the head branch's
    /// tip (creating it when missing). A head branch that does not exist leaves the reference where it
    /// is. One library call, so the answer is one state of the repository.
    ///
    /// # Errors
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Closed`], [`GitError::Reference`].
    pub async fn sync_pull(
        &self,
        id: impl Into<RepoKey>,
        request: SyncPull,
        deadline: impl Into<Deadline>,
    ) -> Result<PullSync, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "sync_pull", deadline, move |repo, cancel| {
                let head = match &request.head_source {
                    HeadSource::Branch => read_branch(repo, &request.head_branch)?,
                    HeadSource::Imported(tip) => tip.as_deref().and_then(|t| parse(repo, t)),
                };
                let base = read_branch(repo, &request.base_branch)?;
                let tracked = parse(repo, &request.tracked_head);
                let full = pull_head_ref(request.number);
                let current = repo.find_reference(&full)?.and_then(|r| r.id);
                // The reference follows the head branch; while the branch is gone it keeps the last tip.
                let target = head.or(tracked.filter(|t| has_commit(repo, t)));
                if let Some(target) = target
                    && current != Some(target)
                {
                    repo.transaction()
                        .update(&full, target, ferabido::Expected::Any)
                        .message("pull request: head updated")
                        .commit()?;
                }
                check_cancel(cancel)?;

                let mut force_pushed = false;
                let mut new_commits = 0;
                if let Some(head) = head
                    && Some(head) != tracked
                {
                    let known = tracked.filter(|t| has_commit(repo, t));
                    force_pushed = match known {
                        Some(old) => !repo.is_ancestor(&old, &head)?,
                        None => true,
                    };
                    let mut range = ferabido::CommitRange::new().include(head.to_hex());
                    let exclude = if force_pushed {
                        base.map(|b| b.to_hex())
                    } else {
                        known.map(|k| k.to_hex())
                    };
                    if let Some(exclude) = exclude {
                        range = range.exclude(exclude);
                    }
                    new_commits = repo.count_commits(&range, &[] as &[String], Some(cancel))?;
                }
                let (merge_base, head_in_base) = match (head, base) {
                    (Some(head), Some(base)) => (
                        repo.merge_base(&base, &head)?.map(ObjectId::from_ferabido),
                        repo.is_ancestor(&head, &base)?,
                    ),
                    _ => (None, false),
                };
                let merged_in = match (head, base) {
                    (Some(head), Some(base)) if head_in_base => {
                        containing_commit(repo, cancel, &head, &base)?
                    }
                    _ => None,
                };
                Ok(PullSync {
                    head: head.map(ObjectId::from_ferabido),
                    base: base.map(ObjectId::from_ferabido),
                    merge_base,
                    head_in_base,
                    merged_in,
                    force_pushed,
                    new_commits,
                })
            })
            .await
    }

    /// Merges `head` into `base` in memory (the library's tree merge against their merge base) and says
    /// whether it conflicts and where. No reference moves, no work tree or index is used.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`] (a tip is not a commit of the repository), [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`], [`GitError::Library`].
    pub async fn check_merge(
        &self,
        id: impl Into<RepoKey>,
        base: &str,
        head: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<MergeCheck, GitError> {
        let key = id.into();
        let (base, head) = (base.to_owned(), head.to_owned());
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "check_merge",
                deadline,
                move |repo, cancel| {
                    let (Some(base), Some(head)) = (parse(repo, &base), parse(repo, &head)) else {
                        return Err(GitError::RevisionNotFound);
                    };
                    if !has_commit(repo, &base) || !has_commit(repo, &head) {
                        return Err(GitError::RevisionNotFound);
                    }
                    if repo.is_ancestor(&head, &base)? {
                        return Ok(MergeCheck {
                            merge_base: repo.merge_base(&base, &head)?.map(ObjectId::from_ferabido),
                            already_merged: true,
                            conflicts: Vec::new(),
                            conflict_total: 0,
                        });
                    }
                    check_cancel(cancel)?;
                    let Some(merge_base) = repo.merge_base(&base, &head)? else {
                        return Ok(MergeCheck {
                            merge_base: None,
                            already_merged: false,
                            conflicts: Vec::new(),
                            conflict_total: 0,
                        });
                    };
                    let merged = repo.merge_trees(
                        merge_base,
                        base,
                        head,
                        &ferabido::MergeOptions::new().cancel(cancel.clone()),
                    )?;
                    let mut paths: Vec<String> = merged.conflicts.iter().map(|c| lossy(&c.path)).collect();
                    paths.sort();
                    paths.dedup();
                    let conflict_total = paths.len();
                    paths.truncate(MAX_CONFLICT_PATHS);
                    Ok(MergeCheck {
                        merge_base: Some(ObjectId::from_ferabido(merge_base)),
                        already_merged: false,
                        conflicts: paths,
                        conflict_total,
                    })
                },
            )
            .await
    }

    /// Points `refs/pull/<number>/head` at `commit` (any old value).
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`] (not a commit of the repository), [`GitError::Reference`],
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn set_pull_head(
        &self,
        id: impl Into<RepoKey>,
        number: i64,
        commit: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<(), GitError> {
        let key = id.into();
        let commit = commit.to_owned();
        self.executor()
            .with_repo(key, self.path(key), "set_pull_head", deadline, move |repo, _| {
                let Some(id) = parse(repo, &commit).filter(|id| has_commit(repo, id)) else {
                    return Err(GitError::RevisionNotFound);
                };
                repo.transaction()
                    .update(pull_head_ref(number), id, ferabido::Expected::Any)
                    .message("pull request: opened")
                    .commit()?;
                Ok(())
            })
            .await
    }

    /// Whether `ancestor` is reachable from `descendant` (a commit is its own ancestor); both are
    /// revisions in the sense of [`resolve_revision`](crate::RepoStorage::resolve_revision).
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn is_ancestor_of(
        &self,
        id: impl Into<RepoKey>,
        ancestor: &str,
        descendant: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<bool, GitError> {
        let key = id.into();
        let (a, d) = (ancestor.to_owned(), descendant.to_owned());
        self.executor()
            .with_repo(key, self.path(key), "is_ancestor", deadline, move |repo, _| {
                let a = crate::code::rev::resolve(repo, &a)?.commit.0;
                let d = crate::code::rev::resolve(repo, &d)?.commit.0;
                Ok(repo.is_ancestor(&a, &d)?)
            })
            .await
    }

    /// Which of `commits` belong to a pull request: reachable from `head` and not from `merge_base`
    /// (`None`: every ancestor of `head`). The answers are in the order of `commits`; a commit that is
    /// not in the repository does not belong.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`] (`head` or `merge_base`), [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn pull_contains(
        &self,
        id: impl Into<RepoKey>,
        head: &str,
        merge_base: Option<&str>,
        commits: Vec<String>,
        deadline: impl Into<Deadline>,
    ) -> Result<Vec<bool>, GitError> {
        let key = id.into();
        let (head, merge_base) = (head.to_owned(), merge_base.map(str::to_owned));
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "pull_contains",
                deadline,
                move |repo, cancel| {
                    let head = parse(repo, &head).ok_or(GitError::RevisionNotFound)?;
                    let base = match &merge_base {
                        Some(hex) => Some(parse(repo, hex).ok_or(GitError::RevisionNotFound)?),
                        None => None,
                    };
                    let mut out = Vec::with_capacity(commits.len());
                    for hex in &commits {
                        check_cancel(cancel)?;
                        let inside = match parse(repo, hex).filter(|c| has_commit(repo, c)) {
                            Some(c) => {
                                repo.is_ancestor(&c, &head)?
                                    && match &base {
                                        Some(base) => !repo.is_ancestor(&c, base)?,
                                        None => true,
                                    }
                            }
                            None => false,
                        };
                        out.push(inside);
                    }
                    Ok(out)
                },
            )
            .await
    }
}
