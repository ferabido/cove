//! The last commit per entry of a directory (E07.6, docs/dev/code-cache.md): a typed wrapper of
//! `ferabido::Repository::last_commits`, plus the one cheap read the cache in `cove-core` needs to reuse
//! entries of unchanged directories ([`RepoStorage::dir_trees`]).
//!
//! Commit ids cross this boundary as lower-case hexadecimal text, names as text (a name that is not UTF-8
//! is converted lossily, as every listing of the forge does).

use std::time::Duration;

use crate::executor::Deadline;
use crate::{GitError, RepoKey, RepoStorage};

/// One entry of a directory and the commit that last changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommitEntry {
    /// The name of the entry (one path component).
    pub name: String,
    /// The commit `git log -1 <commit> -- <dir>/<name>` shows, as hex; `None` when the time budget ran
    /// out before the walk got there.
    pub commit: Option<String>,
}

/// The answer of [`RepoStorage::last_commits`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommits {
    /// The entries of the directory, in tree order.
    pub entries: Vec<LastCommitEntry>,
    /// Every entry has its commit. `false` after the time budget ran out.
    pub complete: bool,
    /// How many commits the walk looked at.
    pub commits_visited: u64,
    /// How many pairs of directory trees the walk compared.
    pub trees_compared: u64,
}

/// The tree of a directory at a commit and at its parents, from [`RepoStorage::dir_trees`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirTrees {
    /// The id of the directory's tree at the commit (hex).
    pub tree: String,
    /// The parents of the commit, first parent first, each with the id of the directory's tree there;
    /// `None` when the directory does not exist in that parent.
    pub parents: Vec<(String, Option<String>)>,
}

/// Parses a hex commit name; the error is a plain library error (the caller validated the text already).
fn parse_id(hex: &str) -> Result<ferabido::ObjectId, GitError> {
    ferabido::ObjectId::from_hex_any(hex.as_bytes())
        .map_err(|e| GitError::Library(format!("bad object id: {e}")))
}

/// The components of a normalized directory path (`""` is the root).
fn components(dir: &str) -> Vec<&str> {
    dir.split('/').filter(|c| !c.is_empty()).collect()
}

/// The id of the tree at `comps` below `root`; `None` when a component is missing or not a directory.
fn tree_at(
    repo: &ferabido::Repository,
    root: ferabido::ObjectId,
    comps: &[&str],
) -> Result<Option<ferabido::ObjectId>, GitError> {
    let mut id = root;
    for comp in comps {
        let tree = repo.find_tree(&id)?;
        match tree.get(comp) {
            Some(entry) if entry.mode.is_tree() => id = entry.id,
            _ => return Ok(None),
        }
    }
    Ok(Some(id))
}

impl RepoStorage {
    /// The last commit of every entry of directory `dir` (`""`: the root; `a/b`; no leading or trailing
    /// `/`) at `commit` in repository `id`. With a `time_budget` the walk stops after about that long and
    /// returns what it found (`complete == false`); the deadline and cancellation of the call apply
    /// besides.
    ///
    /// `Ok(None)`: `dir` is not a directory of `commit`.
    ///
    /// # Errors
    /// [`GitError::NotFound`] (no repository), [`GitError::DeadlineExceeded`], [`GitError::Cancelled`],
    /// [`GitError::Closed`], [`GitError::Library`] (an unknown commit, a path with `.`/`..`/empty
    /// components, damaged objects).
    pub async fn last_commits(
        &self,
        id: impl Into<RepoKey>,
        commit: &str,
        dir: &str,
        time_budget: Option<Duration>,
        deadline: impl Into<Deadline>,
    ) -> Result<Option<LastCommits>, GitError> {
        let key = id.into();
        let commit = parse_id(commit)?;
        let dir = dir.to_owned();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "last_commits",
                deadline,
                move |repo, cancel| {
                    let mut options = ferabido::LastCommitOptions::new().cancel(cancel.clone());
                    if let Some(budget) = time_budget {
                        options = options.time_budget(budget);
                    }
                    let found = match repo.last_commits(&commit, dir.as_bytes(), options) {
                        Ok(found) => found,
                        Err(ferabido::Error::PathNotFound { .. }) => return Ok(None),
                        Err(e) => return Err(e.into()),
                    };
                    Ok(Some(LastCommits {
                        entries: found
                            .entries
                            .iter()
                            .map(|e| LastCommitEntry {
                                name: String::from_utf8_lossy(AsRef::<[u8]>::as_ref(&e.name)).into_owned(),
                                commit: e.commit.map(|c| c.to_hex()),
                            })
                            .collect(),
                        complete: found.complete,
                        commits_visited: found.commits_visited,
                        trees_compared: found.trees_compared,
                    }))
                },
            )
            .await
    }

    /// The tree id of directory `dir` at `commit` and at each of its parents: what decides whether the
    /// last-commit map of a parent still holds for the commit (an unchanged tree id). Reads the commits
    /// and the trees along `dir` only.
    ///
    /// `Ok(None)`: `dir` is not a directory of `commit`.
    ///
    /// # Errors
    /// As [`last_commits`](Self::last_commits).
    pub async fn dir_trees(
        &self,
        id: impl Into<RepoKey>,
        commit: &str,
        dir: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<Option<DirTrees>, GitError> {
        let key = id.into();
        let commit = parse_id(commit)?;
        let dir = dir.to_owned();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "dir_trees",
                deadline,
                move |repo, _cancel| {
                    let comps = components(&dir);
                    let this = repo.find_commit(&commit)?;
                    let Some(tree) = tree_at(repo, this.tree, &comps)? else {
                        return Ok(None);
                    };
                    let mut parents = Vec::with_capacity(this.parents.len());
                    for parent in &this.parents {
                        let parent_tree = repo.find_commit(parent)?.tree;
                        let at = tree_at(repo, parent_tree, &comps)?;
                        parents.push((parent.to_hex(), at.map(|t| t.to_hex())));
                    }
                    Ok(Some(DirTrees {
                        tree: tree.to_hex(),
                        parents,
                    }))
                },
            )
            .await
    }
}
