//! Directories and file search at a revision (E07.1).

use std::collections::HashMap;
use std::time::Duration;

use crate::code::{EntryKind, Located, check_cancel, locate, lossy, rev, split_path};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// Where a directory page continues: entries are ordered directories first, then everything else, each
/// group by name in byte order. A keyset cursor: the position of the last entry of the previous page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryPosition {
    /// The last entry was a directory.
    pub directory: bool,
    /// Its name.
    pub name: String,
}

impl EntryPosition {
    fn key(&self) -> (bool, &[u8]) {
        (!self.directory, self.name.as_bytes())
    }
}

/// A request for [`RepoStorage::list_directory`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListDirectory {
    /// The revision (see [`RepoStorage::resolve_revision`]).
    pub rev: String,
    /// The directory (`""`: the root).
    pub path: String,
    /// Continue after this entry.
    pub after: Option<EntryPosition>,
    /// The page size (at least 1).
    pub limit: usize,
}

/// The last commit that changed an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommit {
    /// The commit.
    pub commit: ObjectId,
    /// The first line of its message.
    pub summary: String,
    /// The author's name.
    pub author: String,
    /// The committer time, Unix seconds.
    pub time: Option<i64>,
}

/// An entry of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// The name (one path component).
    pub name: String,
    /// The path from the root of the repository.
    pub path: String,
    /// What the entry is.
    pub kind: EntryKind,
    /// The object: a tree, a blob, or for a submodule the commit of the other repository.
    pub id: ObjectId,
    /// The size in bytes of a file or symbolic link; `None` for directories and submodules.
    pub size: Option<u64>,
}

/// A page of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryListing {
    /// The revision the listing is of.
    pub revision: rev::Revision,
    /// The directory, normalised (no leading or trailing `/`).
    pub path: String,
    /// The id of the directory's tree.
    pub tree: ObjectId,
    /// The entries of this page.
    pub entries: Vec<DirEntry>,
    /// The number of entries of the whole directory.
    pub total_entries: usize,
    /// There are more entries after the last one.
    pub has_more: bool,
}

/// A request for [`RepoStorage::last_commits`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommitsRequest {
    /// The commit to look back from: a full or abbreviated id, or any revision name.
    pub commit: String,
    /// The directory (`""`: the root).
    pub path: String,
    /// The entries (names in that directory) the answer is wanted for.
    pub names: Vec<String>,
    /// Stop walking after about this long; entries not settled have no commit.
    pub budget: Duration,
}

/// The answer of [`RepoStorage::last_commits`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastCommitsResult {
    /// For each asked name, in the order asked: its last commit, `None` when the budget ran out first (or
    /// the name is not an entry of the directory).
    pub entries: Vec<(String, Option<LastCommit>)>,
    /// Every name has its commit.
    pub complete: bool,
    /// How many commits the walk looked at.
    pub commits_visited: u64,
}

impl RepoStorage {
    /// The last commit that changed each of the given entries of a directory, from `commit` back: what
    /// `git log -1 -- <dir>/<entry>` shows, for all entries in one walk (`last_commits` of the library),
    /// within the time budget. Entries the walk did not reach in time come back without a commit
    /// ([`LastCommitsResult::complete`] is `false`).
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::InvalidPath`], [`GitError::PathNotFound`] (not a
    /// directory of the commit), [`GitError::NotFound`], [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn entry_last_commits(
        &self,
        id: impl Into<RepoKey>,
        request: LastCommitsRequest,
        deadline: impl Into<Deadline>,
    ) -> Result<LastCommitsResult, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "last_commits",
                deadline,
                move |repo, cancel| last_commits(repo, cancel, &request),
            )
            .await
    }
}

impl RepoStorage {
    /// Lists a directory of repository `id` at a revision, a page at a time: directories first, then the
    /// other entries, each group by name. Sizes are read for the entries of the page only. The last commit
    /// per entry is a separate call ([`entry_last_commits`](Self::entry_last_commits)).
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::InvalidPath`],
    /// [`GitError::PathNotFound`], [`GitError::NotADirectory`], [`GitError::NotFound`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn list_directory(
        &self,
        id: impl Into<RepoKey>,
        request: ListDirectory,
        deadline: impl Into<Deadline>,
    ) -> Result<DirectoryListing, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "list_directory",
                deadline,
                move |repo, cancel| list_directory(repo, cancel, &request),
            )
            .await
    }

    /// Finds files by fuzzy path: the characters of `query` must appear in order in the path (case
    /// insensitive); better matches (consecutive characters, word starts, matches in the file name) come
    /// first. The walk visits at most [`FindFiles::max_visited`] entries.
    ///
    /// # Errors
    /// As [`list_directory`](Self::list_directory).
    pub async fn find_files(
        &self,
        id: impl Into<RepoKey>,
        request: FindFiles,
        deadline: impl Into<Deadline>,
    ) -> Result<FoundFiles, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "find_files",
                deadline,
                move |repo, cancel| find_files(repo, cancel, &request),
            )
            .await
    }
}

fn list_directory(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &ListDirectory,
) -> Result<DirectoryListing, GitError> {
    let revision = rev::resolve(repo, &request.rev)?;
    let components = split_path(&request.path)?;
    let dir_tree = match locate(repo, &revision.tree.0, &components)? {
        Located::Root(id) => id,
        Located::Entry { mode, id } if mode.is_tree() => id,
        Located::Entry { .. } => return Err(GitError::NotADirectory),
    };
    let path = components.join("/");
    let tree = repo.find_tree(&dir_tree)?;
    // Directories first, then the rest, each by name.
    let mut all: Vec<(bool, Vec<u8>, ferabido::EntryMode, ferabido::ObjectId)> = tree
        .iter()
        .map(|e| (!e.mode.is_tree(), e.name.to_vec(), e.mode, e.id))
        .collect();
    all.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let total_entries = all.len();
    check_cancel(cancel)?;

    let start = match &request.after {
        Some(after) => {
            let key = after.key();
            all.partition_point(|e| (e.0, e.1.as_slice()) <= key)
        }
        None => 0,
    };
    let limit = request.limit.max(1);
    let end = start.saturating_add(limit).min(all.len());
    let has_more = end < all.len();
    let page = &all[start..end];

    let mut entries = Vec::with_capacity(page.len());
    for (_, name, mode, id) in page {
        check_cancel(cancel)?;
        let kind = EntryKind::of(*mode);
        let size = match kind {
            EntryKind::File | EntryKind::Executable | EntryKind::Symlink => {
                Some(repo.blob_reader(id)?.size())
            }
            EntryKind::Directory | EntryKind::Submodule => None,
        };
        let name = lossy(name);
        let full = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}/{name}")
        };
        entries.push(DirEntry {
            name,
            path: full,
            kind,
            id: ObjectId::from_ferabido(*id),
            size,
        });
    }

    Ok(DirectoryListing {
        revision,
        path,
        tree: ObjectId::from_ferabido(dir_tree),
        entries,
        total_entries,
        has_more,
    })
}

fn last_commits(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &LastCommitsRequest,
) -> Result<LastCommitsResult, GitError> {
    let revision = rev::resolve(repo, &request.commit)?;
    let components = split_path(&request.path)?;
    let path = components.join("/");
    let options = ferabido::LastCommitOptions::new()
        .cancel(cancel.clone())
        .time_budget(request.budget);
    let found = match repo.last_commits(&revision.commit.0, path.as_str(), options) {
        Ok(found) => found,
        Err(ferabido::Error::PathNotFound { .. }) => return Err(GitError::PathNotFound),
        Err(e) => return Err(e.into()),
    };
    let by_name: HashMap<&[u8], Option<ferabido::ObjectId>> = found
        .entries
        .iter()
        .map(|e| (AsRef::<[u8]>::as_ref(&e.name), e.commit))
        .collect();
    let mut details: HashMap<ferabido::ObjectId, LastCommit> = HashMap::new();
    let mut entries = Vec::with_capacity(request.names.len());
    let mut complete = true;
    for name in &request.names {
        let Some(Some(commit)) = by_name.get(name.as_bytes()).copied() else {
            complete = false;
            entries.push((name.clone(), None));
            continue;
        };
        if let std::collections::hash_map::Entry::Vacant(slot) = details.entry(commit) {
            let parsed = repo.find_commit(&commit)?;
            slot.insert(LastCommit {
                commit: ObjectId::from_ferabido(commit),
                summary: lossy(parsed.summary()),
                author: lossy(&parsed.author.name),
                time: parsed.committer.time.map(|t| t.seconds),
            });
        }
        entries.push((name.clone(), details.get(&commit).cloned()));
    }
    Ok(LastCommitsResult {
        entries,
        complete: complete && found.complete,
        commits_visited: found.commits_visited,
    })
}

/// A request for [`RepoStorage::find_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindFiles {
    /// The revision.
    pub rev: String,
    /// The fuzzy query (not empty).
    pub query: String,
    /// Search only below this directory (`""`: everywhere).
    pub under: String,
    /// At most this many matches (at least 1).
    pub limit: usize,
    /// The walk stops after this many tree entries (`truncated` is set).
    pub max_visited: usize,
}

/// A file that matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFile {
    /// The path from the root of the repository.
    pub path: String,
    /// What it is (a file, an executable, a symbolic link or a submodule).
    pub kind: EntryKind,
    /// The match score; higher is better.
    pub score: i32,
}

/// The result of [`RepoStorage::find_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundFiles {
    /// The revision searched.
    pub revision: rev::Revision,
    /// The best matches, best first (ties by path).
    pub matches: Vec<FoundFile>,
    /// How many tree entries the walk looked at.
    pub visited: usize,
    /// The walk stopped at the limit before it saw everything: better matches may exist.
    pub truncated: bool,
}

fn find_files(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &FindFiles,
) -> Result<FoundFiles, GitError> {
    let revision = rev::resolve(repo, &request.rev)?;
    let under = split_path(&request.under)?;
    let start = match locate(repo, &revision.tree.0, &under)? {
        Located::Root(id) => id,
        Located::Entry { mode, id } if mode.is_tree() => id,
        Located::Entry { .. } => return Err(GitError::NotADirectory),
    };
    let query: Vec<char> = request
        .query
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let limit = request.limit.max(1);
    let mut best: Vec<FoundFile> = Vec::new();
    let mut visited = 0usize;
    let mut truncated = false;
    let mut stack: Vec<(ferabido::ObjectId, String)> = vec![(start, under.join("/"))];
    'walk: while let Some((tree_id, prefix)) = stack.pop() {
        let tree = repo.find_tree(&tree_id)?;
        for entry in tree.iter() {
            visited += 1;
            if visited.is_multiple_of(256) {
                check_cancel(cancel)?;
            }
            if visited > request.max_visited {
                truncated = true;
                break 'walk;
            }
            let name = lossy(entry.name);
            let path = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.mode.is_tree() {
                stack.push((entry.id, path));
                continue;
            }
            let Some(score) = fuzzy_score(&query, &path) else {
                continue;
            };
            let found = FoundFile {
                path,
                kind: EntryKind::of(entry.mode),
                score,
            };
            insert_best(&mut best, found, limit);
        }
    }
    Ok(FoundFiles {
        revision,
        matches: best,
        visited: visited.min(request.max_visited),
        truncated,
    })
}

fn insert_best(best: &mut Vec<FoundFile>, found: FoundFile, limit: usize) {
    let order = |a: &FoundFile, b: &FoundFile| b.score.cmp(&a.score).then_with(|| a.path.cmp(&b.path));
    if best.len() == limit
        && let Some(worst) = best.last()
        && order(&found, worst) != std::cmp::Ordering::Less
    {
        return;
    }
    let at = best.partition_point(|b| order(b, &found) == std::cmp::Ordering::Less);
    best.insert(at, found);
    best.truncate(limit);
}

const NEG: i32 = i32::MIN / 2;
const MATCH: i32 = 16;
const CONSECUTIVE: i32 = 8;
const GAP_START: i32 = 3;
const GAP_EXTEND: i32 = 1;

fn boundary_bonus(chars: &[char], i: usize) -> i32 {
    let Some(&c) = chars.get(i) else { return 0 };
    if i == 0 {
        return 12;
    }
    let prev = chars[i - 1];
    if prev == '/' {
        12
    } else if matches!(prev, '_' | '-' | '.' | ' ') {
        8
    } else if prev.is_lowercase() && c.is_uppercase() {
        6
    } else {
        0
    }
}

/// How well `query` (lower case, without spaces) matches `path`: `None` unless its characters appear in
/// order in the path, ignoring case. Higher scores are better: runs of consecutive characters and
/// matches at the start of path components and words count more, gaps cost, a match within the file name
/// gets a bonus, and shorter paths win ties.
///
/// ```
/// use cove_git::code::fuzzy_score;
/// let q: Vec<char> = "mainrs".chars().collect();
/// assert!(fuzzy_score(&q, "src/main.rs") > fuzzy_score(&q, "src/migrations/archive/notes.rs"));
/// assert_eq!(fuzzy_score(&q, "README.md"), None);
/// ```
#[must_use]
pub fn fuzzy_score(query: &[char], path: &str) -> Option<i32> {
    if query.is_empty() {
        return None;
    }
    let original: Vec<char> = path.chars().collect();
    let lower: Vec<char> = path.to_lowercase().chars().collect();
    // Lower-casing can change the length (rare Unicode); then compare on the lowered text only.
    let original = if original.len() == lower.len() {
        original
    } else {
        lower.clone()
    };
    let n = lower.len();
    // A quick subsequence test first.
    let mut at = 0;
    for &q in query {
        at += lower[at..].iter().position(|&c| c == q)? + 1;
    }
    let mut prev = vec![NEG; n];
    for (j, &q) in query.iter().enumerate() {
        let mut cur = vec![NEG; n];
        let mut gapped = NEG;
        for i in 0..n {
            // `gapped`: the best earlier match at least one character back, decayed by the gap.
            gapped = if i >= 2 {
                (gapped - GAP_EXTEND).max(prev[i - 2] - GAP_START)
            } else {
                gapped - GAP_EXTEND
            };
            if lower[i] != q {
                continue;
            }
            let bonus = boundary_bonus(&original, i);
            if j == 0 {
                cur[i] = MATCH + bonus - i32::try_from(i.min(8)).unwrap_or(8) / 2;
            } else {
                let consecutive = if i >= 1 && prev[i - 1] > NEG / 2 {
                    prev[i - 1] + CONSECUTIVE.max(bonus)
                } else {
                    NEG
                };
                let best = consecutive.max(gapped.max(NEG));
                if best > NEG / 2 {
                    cur[i] = best + MATCH + bonus.min(CONSECUTIVE);
                }
            }
        }
        prev = cur;
    }
    let mut score = prev.iter().copied().max().filter(|s| *s > NEG / 2)?;
    // The file name.
    let name_start = lower.iter().rposition(|&c| c == '/').map_or(0, |p| p + 1);
    let name: String = lower[name_start..].iter().collect();
    let joined: String = query.iter().collect();
    if name == joined {
        score += 60;
    } else if name.contains(&joined) {
        score += 30;
    }
    score -= i32::try_from(n / 8).unwrap_or(0);
    Some(score)
}
