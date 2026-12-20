//! Commit history: the log with a resumable cursor, commit details, cached counts (E07.3).
//!
//! # The log cursor
//!
//! A page of the log is the next `limit` commits of the walk `git log` does (newest committer date first).
//! The walk must be *resumable* without counting what came before, so that page 1,000 costs what page 1
//! costs. The library's walk keeps a queue of commits it has reached and not shown yet, ordered by date; a
//! page ends with the queue in some state, and that state is what the cursor holds ([`LogResume::frontier`]):
//!
//! * The queue after the last shown commit `E` is made of commits that are parents of shown commits (or the
//!   start commits), have not been shown, and are not newer than `E` (a newer one would have been taken
//!   from the queue before `E`).
//! * A newer commit that was not shown was *walked past* (a filter hid it); its followed parents take its
//!   place, until every member is not newer than `E`. For a path filter a merge is followed through its first
//!   parent that has the same entry at the path (git's default simplification), otherwise through all
//!   parents.
//! * Commits with the same date as `E` that were shown already are listed in [`LogResume::seen`] and are
//!   skipped when the walk meets them again (the order among equal dates is the walk's, not a rule).
//!
//! The next page is then an ordinary library walk that starts at the frontier, with the same exclusions
//! (`^commit`) and filters. Its cost does not depend on the page number. With a path filter, a long stretch
//! without a matching commit is walked again by the page that ends before it; a clock that runs backwards
//! (a parent newer than its child) can show a commit twice or in another place, which `seen` only covers for
//! equal dates.

use std::collections::HashSet;

use crate::code::{Located, RefKind, check_cancel, locate, lossy, refs, rev, split_path};
use crate::executor::Deadline;
use crate::{GitError, ObjectId, RepoKey, RepoStorage};

/// The most commits looked at to find the state of the queue after a page.
const MAX_EXPAND: usize = 50_000;
/// The most commits the cursor carries as the queue.
const MAX_FRONTIER: usize = 256;
/// The most equal-date commits the cursor remembers.
const MAX_SEEN: usize = 256;

/// A person on a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    /// The name (lossy UTF-8).
    pub name: String,
    /// The e-mail address.
    pub email: String,
    /// Unix seconds; `None` when the commit has no well-formed date.
    pub time: Option<i64>,
    /// The offset of the time zone from UTC in minutes, east positive.
    pub offset_minutes: i32,
}

impl Person {
    fn of(signature: &ferabido::Signature) -> Person {
        Person {
            name: lossy(&signature.name),
            email: lossy(&signature.email),
            time: signature.time.map(|t| t.seconds),
            offset_minutes: signature.time.map_or(0, |t| t.offset_minutes),
        }
    }
}

/// A commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// The commit.
    pub id: ObjectId,
    /// Its root tree.
    pub tree: ObjectId,
    /// The parents, first parent first.
    pub parents: Vec<ObjectId>,
    /// Who wrote the change.
    pub author: Person,
    /// Who made the commit.
    pub committer: Person,
    /// The whole message (lossy UTF-8).
    pub message: String,
}

impl CommitInfo {
    pub(crate) fn of(commit: &ferabido::Commit) -> CommitInfo {
        CommitInfo {
            id: ObjectId::from_ferabido(commit.id),
            tree: ObjectId::from_ferabido(commit.tree),
            parents: commit
                .parents
                .iter()
                .copied()
                .map(ObjectId::from_ferabido)
                .collect(),
            author: Person::of(&commit.author),
            committer: Person::of(&commit.committer),
            message: lossy(&commit.message),
        }
    }

    /// The first line of the message.
    #[must_use]
    pub fn summary(&self) -> &str {
        self.message.lines().next().unwrap_or("").trim_end()
    }
}

/// Where a log page continues (see the module documentation). Opaque to callers: hand back what the
/// previous page returned.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogResume {
    /// The commits the walk starts from (hex).
    pub frontier: Vec<String>,
    /// The commits whose history is left out (hex), as `^commit`.
    pub exclude: Vec<String>,
    /// Commits with the date of the last shown commit that were shown already (hex).
    pub seen: Vec<String>,
    /// The path being followed (it changes when renames are followed).
    pub path: Option<String>,
}

/// A request for [`RepoStorage::log`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogQuery {
    /// The revision to start from (see [`RepoStorage::resolve_revision`]); ignored when `resume` is set.
    pub rev: String,
    /// Revisions whose history is left out (`a..b` is `rev: b, exclude: [a]`); ignored when `resume` is set.
    pub exclude: Vec<String>,
    /// Continue here instead of at `rev`.
    pub resume: Option<LogResume>,
    /// Only commits that change this path (a file or a directory, taken literally).
    pub path: Option<String>,
    /// With a file `path`: continue the history under the file's earlier name when it was renamed.
    pub follow: bool,
    /// Only commits whose author (`Name <email>`) contains this text, ignoring case.
    pub author: Option<String>,
    /// Only commits with a message line that contains this text, ignoring case.
    pub message: Option<String>,
    /// Follow only the first parent of merges.
    pub first_parent: bool,
    /// The page size (at least 1).
    pub limit: usize,
}

/// A page of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitLog {
    /// The commits, newest first.
    pub items: Vec<CommitInfo>,
    /// Where the next page continues; `None` after the last page.
    pub next: Option<LogResume>,
    /// The commit the first page started at (the revision resolved), when this is the first page.
    pub start: Option<ObjectId>,
    /// The path the commits of the page were found under at the end of the page (differs from the asked
    /// path after a followed rename).
    pub path: Option<String>,
}

fn parse(repo: &ferabido::Repository, hex: &str) -> Result<ferabido::ObjectId, GitError> {
    let id = ferabido::ObjectId::from_hex(repo.object_format(), hex.as_bytes())
        .map_err(|_| GitError::InvalidCursor)?;
    if repo.exists(&id) {
        Ok(id)
    } else {
        Err(GitError::InvalidCursor)
    }
}

fn literal(path: &str) -> String {
    format!(":(literal){path}")
}

fn time_of(commit: &ferabido::Commit) -> i64 {
    commit.committer.time.map_or(0, |t| t.seconds)
}

/// The mode and id of `path` in a tree, `None` when absent.
fn entry_at(
    repo: &ferabido::Repository,
    tree: &ferabido::ObjectId,
    comps: &[&str],
) -> Result<Option<(u32, ferabido::ObjectId)>, GitError> {
    match locate(repo, tree, comps) {
        Ok(Located::Root(id)) => Ok(Some((0o040_000, id))),
        Ok(Located::Entry { mode, id }) => Ok(Some((mode.bits(), id))),
        Err(GitError::PathNotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The parents the walk goes on with after `commit` when it did not show it.
fn followed(
    repo: &ferabido::Repository,
    commit: &ferabido::Commit,
    path: Option<&str>,
    first_parent: bool,
) -> Result<Vec<ferabido::ObjectId>, GitError> {
    if first_parent {
        return Ok(commit.parents.first().copied().into_iter().collect());
    }
    if let Some(path) = path
        && commit.parents.len() > 1
    {
        let comps = split_path(path)?;
        let mine = entry_at(repo, &commit.tree, &comps)?;
        for parent in &commit.parents {
            let tree = repo.find_commit(parent)?.tree;
            if entry_at(repo, &tree, &comps)? == mine {
                return Ok(vec![*parent]);
            }
        }
    }
    Ok(commit.parents.clone())
}

/// The path a renamed file had before `last` (the oldest commit shown) added it under `path`.
fn rename_source(
    repo: &ferabido::Repository,
    last: &ferabido::Commit,
    path: &str,
) -> Result<Option<(String, ferabido::ObjectId)>, GitError> {
    let Some(parent) = last.parents.first() else {
        return Ok(None);
    };
    let comps = split_path(path)?;
    let parent_tree = repo.find_commit(parent)?.tree;
    match (
        entry_at(repo, &last.tree, &comps)?,
        entry_at(repo, &parent_tree, &comps)?,
    ) {
        (Some((mode, _)), None) if mode != 0o040_000 => {}
        _ => return Ok(None),
    }
    let diff =
        repo.diff(ferabido::DiffOptions::tree_to_tree(Some(parent_tree), Some(last.tree)).renames(true))?;
    for entry in diff.entries() {
        if entry.status() == ferabido::DiffStatus::Renamed && lossy(entry.new_path()) == path {
            return Ok(Some((lossy(entry.old_path()), *parent)));
        }
    }
    Ok(None)
}

fn log_page(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    query: &LogQuery,
) -> Result<CommitLog, GitError> {
    let limit = query.limit.max(1);
    let mut start = None;
    let (mut tips, exclude, mut seen, mut path) = match &query.resume {
        Some(resume) => {
            let tips = resume
                .frontier
                .iter()
                .map(|h| parse(repo, h))
                .collect::<Result<Vec<_>, _>>()?;
            let exclude = resume
                .exclude
                .iter()
                .map(|h| parse(repo, h))
                .collect::<Result<Vec<_>, _>>()?;
            let seen = resume
                .seen
                .iter()
                .map(|h| parse(repo, h))
                .collect::<Result<Vec<_>, _>>()?;
            (tips, exclude, seen, resume.path.clone())
        }
        None => {
            let tip = rev::resolve(repo, &query.rev)?.commit.0;
            start = Some(ObjectId::from_ferabido(tip));
            let mut exclude = Vec::new();
            for spec in &query.exclude {
                exclude.push(rev::resolve(repo, spec)?.commit.0);
            }
            (vec![tip], exclude, Vec::new(), query.path.clone())
        }
    };
    if let Some(p) = &path {
        split_path(p)?;
    }
    let filtered = path.is_some() || query.author.is_some() || query.message.is_some();
    let mut items: Vec<ferabido::Commit> = Vec::new();
    let mut has_more = false;
    // The queue the library walk started with in the last round, for the cursor.
    loop {
        check_cancel(cancel)?;
        let want = limit - items.len();
        let mut options = ferabido::LogOptions::new()
            .cancel(cancel.clone())
            .first_parent(query.first_parent)
            .max_count(want + 1 + seen.len());
        for tip in &tips {
            options = options.rev(tip.to_hex());
        }
        for ex in &exclude {
            options = options.rev(format!("^{}", ex.to_hex()));
        }
        if let Some(p) = &path {
            options = options.path(literal(p));
        }
        if let Some(author) = &query.author {
            options = options.author(author.clone());
        }
        if let Some(message) = &query.message {
            options = options.grep(message.clone());
        }
        if filtered {
            options = options
                .pattern_syntax(ferabido::PatternSyntax::Fixed)
                .ignore_case(true);
        }
        for commit in repo.log(options)? {
            let commit = commit?;
            if seen.contains(&commit.id) {
                continue;
            }
            if items.len() == limit {
                has_more = true;
                break;
            }
            items.push(commit);
        }
        if has_more || !query.follow {
            break;
        }
        let (Some(current), Some(last)) = (&path, items.last()) else {
            break;
        };
        let Some((old, parent)) = rename_source(repo, last, current)? else {
            break;
        };
        path = Some(old);
        tips = vec![parent];
        seen.clear();
    }

    let next = if has_more {
        Some(resume_after(
            repo,
            &items,
            &tips,
            &exclude,
            &seen,
            path.as_deref(),
            query.first_parent,
        )?)
    } else {
        None
    };
    Ok(CommitLog {
        items: items.iter().map(CommitInfo::of).collect(),
        next,
        start,
        path,
    })
}

/// The state of the walk after `items` were shown (see the module documentation).
fn resume_after(
    repo: &ferabido::Repository,
    items: &[ferabido::Commit],
    tips: &[ferabido::ObjectId],
    exclude: &[ferabido::ObjectId],
    seen: &[ferabido::ObjectId],
    path: Option<&str>,
    first_parent: bool,
) -> Result<LogResume, GitError> {
    let cutoff = items.last().map_or(0, time_of);
    let shown: HashSet<ferabido::ObjectId> = items.iter().map(|c| c.id).collect();
    // The queue in the order its members were reached: equal dates keep that order.
    let mut queue: Vec<(ferabido::ObjectId, i64)> = Vec::new();
    let add = |id: ferabido::ObjectId, queue: &mut Vec<(ferabido::ObjectId, i64)>| -> Result<(), GitError> {
        if !shown.contains(&id) && !queue.iter().any(|(q, _)| *q == id) {
            queue.push((id, time_of(&repo.find_commit(&id)?)));
        }
        Ok(())
    };
    for tip in tips {
        add(*tip, &mut queue)?;
    }
    for commit in items {
        let parents = if first_parent {
            &commit.parents[..commit.parents.len().min(1)]
        } else {
            &commit.parents[..]
        };
        for parent in parents {
            add(*parent, &mut queue)?;
        }
    }
    // Commits newer than the last shown one were taken off the queue before it: walked past, not shown.
    let mut expanded: HashSet<ferabido::ObjectId> = HashSet::new();
    let mut budget = MAX_EXPAND;
    while let Some(at) = (0..queue.len()).max_by_key(|i| (queue[*i].1, std::cmp::Reverse(*i))) {
        let (id, time) = queue[at];
        if time <= cutoff || budget == 0 {
            break;
        }
        budget -= 1;
        queue.remove(at);
        if !expanded.insert(id) {
            continue;
        }
        let commit = repo.find_commit(&id)?;
        for parent in followed(repo, &commit, path, first_parent)? {
            if !expanded.contains(&parent) {
                add(parent, &mut queue)?;
            }
        }
    }
    queue.sort_by_key(|(_, time)| std::cmp::Reverse(*time));
    queue.truncate(MAX_FRONTIER);

    let mut tied: Vec<String> = Vec::new();
    for commit in items.iter().rev() {
        if time_of(commit) == cutoff && tied.len() < MAX_SEEN {
            tied.push(commit.id.to_hex());
        }
    }
    for id in seen {
        if tied.len() < MAX_SEEN && repo.find_commit(id).is_ok_and(|c| time_of(&c) == cutoff) {
            tied.push(id.to_hex());
        }
    }
    Ok(LogResume {
        frontier: queue.iter().map(|(id, _)| id.to_hex()).collect(),
        exclude: exclude.iter().map(ferabido::ObjectId::to_hex).collect(),
        seen: tied,
        path: path.map(str::to_owned),
    })
}

/// A request for [`RepoStorage::count_commits`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CountCommits {
    /// The revision whose history is counted.
    pub rev: String,
    /// Revisions whose history is left out.
    pub exclude: Vec<String>,
    /// Count only commits that change this path.
    pub path: Option<String>,
}

/// The result of [`RepoStorage::count_commits`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitCount {
    /// The commit `rev` resolved to.
    pub commit: ObjectId,
    /// The number of commits.
    pub count: u64,
}

/// A branch or tag that contains a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainingRef {
    /// Branch or tag.
    pub kind: RefKind,
    /// The short name.
    pub name: String,
    /// The full name.
    pub full_name: String,
}

/// A commit with the references that contain it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDetails {
    /// The commit.
    pub commit: CommitInfo,
    /// Its parents in short form.
    pub parents: Vec<CommitHead>,
    /// Branches (by name), then tags (by name), that contain the commit.
    pub containing: Vec<ContainingRef>,
    /// Not every reference was looked at, or more contain the commit than `limit` allows.
    pub containing_truncated: bool,
}

/// A commit in short form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitHead {
    /// The commit.
    pub id: ObjectId,
    /// The first line of the message.
    pub summary: String,
    /// The author's name.
    pub author: String,
    /// The committer time, Unix seconds.
    pub time: Option<i64>,
}

/// A request for [`RepoStorage::commit_details`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetCommit {
    /// The revision (a commit, a branch, a tag...).
    pub rev: String,
    /// Report at most this many containing references (0: none are looked for).
    pub contain_limit: usize,
    /// Look at most at this many branches and tags.
    pub contain_scan: usize,
}

impl RepoStorage {
    /// One page of the history from a revision (or from a cursor), newest first. See the module
    /// documentation for how pages resume.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::AmbiguousRevision`], [`GitError::InvalidPath`],
    /// [`GitError::InvalidCursor`], [`GitError::NotFound`], [`GitError::DeadlineExceeded`],
    /// [`GitError::Closed`].
    pub async fn log(
        &self,
        id: impl Into<RepoKey>,
        query: LogQuery,
        deadline: impl Into<Deadline>,
    ) -> Result<CommitLog, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(key, self.path(key), "log", deadline, move |repo, cancel| {
                log_page(repo, cancel, &query)
            })
            .await
    }

    /// Counts the commits of a revision (`git rev-list --count`), as the library does it: from a bitmap or
    /// the commit-graph when the repository has them, else by walking. The caller caches the number per
    /// commit.
    ///
    /// # Errors
    /// As [`log`](Self::log); a long walk ends with [`GitError::DeadlineExceeded`].
    pub async fn count_commits(
        &self,
        id: impl Into<RepoKey>,
        query: CountCommits,
        deadline: impl Into<Deadline>,
    ) -> Result<CommitCount, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "count_commits",
                deadline,
                move |repo, cancel| {
                    let tip = rev::resolve(repo, &query.rev)?.commit.0;
                    let mut range = ferabido::CommitRange::new().include(tip.to_hex());
                    for spec in &query.exclude {
                        range = range.exclude(rev::resolve(repo, spec)?.commit.0.to_hex());
                    }
                    let paths: Vec<String> = match &query.path {
                        Some(p) => {
                            split_path(p)?;
                            vec![literal(p)]
                        }
                        None => Vec::new(),
                    };
                    let count = repo.count_commits(&range, &paths, Some(cancel))?;
                    Ok(CommitCount {
                        commit: ObjectId::from_ferabido(tip),
                        count,
                    })
                },
            )
            .await
    }

    /// The best common ancestor of two commits (`git merge-base`), `None` for unrelated histories.
    ///
    /// # Errors
    /// [`GitError::RevisionNotFound`], [`GitError::NotFound`], [`GitError::DeadlineExceeded`].
    pub async fn merge_base_of(
        &self,
        id: impl Into<RepoKey>,
        a: &str,
        b: &str,
        deadline: impl Into<Deadline>,
    ) -> Result<Option<ObjectId>, GitError> {
        let key = id.into();
        let (a, b) = (a.to_owned(), b.to_owned());
        self.executor()
            .with_repo(key, self.path(key), "merge_base", deadline, move |repo, _| {
                let a = rev::resolve(repo, &a)?.commit.0;
                let b = rev::resolve(repo, &b)?.commit.0;
                Ok(repo.merge_base(&a, &b)?.map(ObjectId::from_ferabido))
            })
            .await
    }

    /// A commit with its parents in short form and the branches and tags that contain it (bounded).
    ///
    /// # Errors
    /// As [`log`](Self::log).
    pub async fn commit_details(
        &self,
        id: impl Into<RepoKey>,
        request: GetCommit,
        deadline: impl Into<Deadline>,
    ) -> Result<CommitDetails, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "commit_details",
                deadline,
                move |repo, cancel| details(repo, cancel, &request),
            )
            .await
    }

    /// The commits with these ids in short form, in the order asked; unknown ids are left out. One call,
    /// no walk.
    ///
    /// # Errors
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn commit_heads(
        &self,
        id: impl Into<RepoKey>,
        ids: Vec<String>,
        deadline: impl Into<Deadline>,
    ) -> Result<Vec<CommitHead>, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "commit_heads",
                deadline,
                move |repo, cancel| {
                    let mut out = Vec::with_capacity(ids.len());
                    for hex in &ids {
                        check_cancel(cancel)?;
                        let Ok(oid) = ferabido::ObjectId::from_hex(repo.object_format(), hex.as_bytes())
                        else {
                            continue;
                        };
                        match repo.find_commit(&oid) {
                            Ok(commit) => out.push(head_of(&commit)),
                            Err(ferabido::Error::ObjectNotFound { .. }) => {}
                            Err(e) => return Err(e.into()),
                        }
                    }
                    Ok(out)
                },
            )
            .await
    }
}

pub(super) fn head_of(commit: &ferabido::Commit) -> CommitHead {
    CommitHead {
        id: ObjectId::from_ferabido(commit.id),
        summary: lossy(commit.summary()),
        author: lossy(&commit.author.name),
        time: commit.committer.time.map(|t| t.seconds),
    }
}

fn details(
    repo: &ferabido::Repository,
    cancel: &ferabido::Cancel,
    request: &GetCommit,
) -> Result<CommitDetails, GitError> {
    let found = rev::resolve(repo, &request.rev)?;
    let commit = repo.find_commit(&found.commit.0)?;
    let mut parents = Vec::new();
    for parent in &commit.parents {
        parents.push(head_of(&repo.find_commit(parent)?));
    }
    let mut containing = Vec::new();
    let mut truncated = false;
    if request.contain_limit > 0 {
        let mut scanned = 0usize;
        'kinds: for kind in [RefKind::Branch, RefKind::Tag] {
            let prefix = match kind {
                RefKind::Branch => "refs/heads/",
                RefKind::Tag => "refs/tags/",
            };
            for reference in repo.references(prefix)? {
                check_cancel(cancel)?;
                if scanned >= request.contain_scan {
                    truncated = true;
                    break 'kinds;
                }
                let Some(target) = reference.id else { continue };
                let tip = match repo.find_object(&target) {
                    Ok(object) => match object.kind {
                        ferabido::ObjectKind::Commit => target,
                        ferabido::ObjectKind::Tag => match refs::peel_tag(repo, target)? {
                            Some(tip) => tip,
                            None => continue,
                        },
                        _ => continue,
                    },
                    Err(ferabido::Error::ObjectNotFound { .. }) => continue,
                    Err(e) => return Err(e.into()),
                };
                scanned += 1;
                if tip != commit.id && !repo.is_ancestor(&commit.id, &tip)? {
                    continue;
                }
                if containing.len() == request.contain_limit {
                    truncated = true;
                    break 'kinds;
                }
                let full = lossy(&reference.name);
                containing.push(ContainingRef {
                    kind,
                    name: full.strip_prefix(prefix).unwrap_or(&full).to_owned(),
                    full_name: full,
                });
            }
        }
    }
    Ok(CommitDetails {
        commit: CommitInfo::of(&commit),
        parents,
        containing,
        containing_truncated: truncated,
    })
}
