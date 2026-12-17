//! History: the commit log, commit details and commit counts (E07.3).
//!
//! `list_commits` pages the history with a **resumable cursor**: the cursor holds the state of the walk
//! (the commits it continues from), not a number, so page 1,000 costs what page 1 costs and the history is
//! never counted. See `cove_git::code` (module `history`) for how the state is derived. A cursor is bound
//! to the request that made it: another repository, revision, path or filter makes it `Invalid` on
//! `cursor`.

use cove_git::code as git;
use serde::{Deserialize, Serialize};

use super::{CommitSummary, GIT_TIMEOUT, ResolvedRevision, authorize, git_error, path_of, revision_of};
use crate::RepoId;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use cove_store::StoreError;

/// The most commits one page of the log has.
pub const MAX_LOG_PAGE: u32 = 100;
/// The default size of a log page.
pub const DEFAULT_LOG_PAGE: u32 = 30;
/// The most revisions a range may leave out.
const MAX_EXCLUDE: usize = 8;
/// The longest author or message filter.
const MAX_FILTER: usize = 256;
/// The longest time a commit count may take before it is given up (the number is then not known).
const COUNT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Containing references reported at most, and looked at most (`get_commit`).
pub const CONTAINING_LIMIT: usize = 20;
/// See [`CONTAINING_LIMIT`].
pub const CONTAINING_SCAN: usize = 500;
/// The longest commit message returned whole; a longer one is cut and `message_truncated` is set.
pub const MAX_MESSAGE_BYTES: usize = 256 * 1024;
const LOG_LIST: &str = "commits";

/// A person on a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Person {
    /// The name.
    pub name: String,
    /// The e-mail address.
    pub email: String,
    /// Unix seconds.
    pub time: Option<i64>,
    /// The offset of the time zone from UTC in minutes, east positive.
    pub offset_minutes: i32,
}

impl From<git::Person> for Person {
    fn from(p: git::Person) -> Self {
        Self {
            name: p.name,
            email: p.email,
            time: p.time,
            offset_minutes: p.offset_minutes,
        }
    }
}

/// A commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Commit {
    /// The commit id (hex).
    pub id: String,
    /// The root tree (hex).
    pub tree: String,
    /// The parents (hex), first parent first.
    pub parents: Vec<String>,
    /// Who wrote the change.
    pub author: Person,
    /// Who made the commit.
    pub committer: Person,
    /// The first line of the message.
    pub summary: String,
    /// The whole message; only in [`get_commit`], not in lists.
    pub message: Option<String>,
    /// The verification of the commit's signature (E20.5); only in [`get_commit`] (lists use
    /// [`crate::signing::verify_signatures`]).
    pub signature: Option<crate::signing::SignatureStatus>,
}

impl Commit {
    fn of(commit: git::CommitInfo, with_message: bool) -> Commit {
        let summary = commit.summary().to_owned();
        Commit {
            id: commit.id.to_hex(),
            tree: commit.tree.to_hex(),
            parents: commit.parents.iter().map(git_hex).collect(),
            author: commit.author.into(),
            committer: commit.committer.into(),
            summary,
            message: with_message.then_some(commit.message),
            signature: None,
        }
    }
}

fn git_hex(id: &cove_git::ObjectId) -> String {
    id.to_hex()
}

impl From<git::CommitHead> for CommitSummary {
    fn from(c: git::CommitHead) -> Self {
        Self {
            id: c.id.to_hex(),
            summary: c.summary,
            author: c.author,
            time: c.time,
        }
    }
}

/// What the cursor of the log holds.
#[derive(Serialize, Deserialize)]
struct LogCursor {
    /// Fingerprint of the request the cursor belongs to.
    f: String,
    /// The commit the first page started at.
    s: String,
    /// The frontier, the left-out commits, the equal-date commits seen, the followed path.
    fr: Vec<String>,
    ex: Vec<String>,
    se: Vec<String>,
    p: Option<String>,
}

fn is_object_name(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// FNV-1a over the text: a stable fingerprint, not a secret.
fn fingerprint(parts: &[&str]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// Input of [`list_commits`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListCommits {
    /// The repository.
    pub repo: RepoRef,
    /// The revision to start from; `HEAD` when absent.
    pub rev: Option<String>,
    /// Revisions whose history is left out: `exclude: [a]` with `rev: b` is the range `a..b`.
    pub exclude: Vec<String>,
    /// Only commits that change this path (a file or a directory).
    pub path: Option<String>,
    /// With a file `path`: continue under the file's earlier names across renames.
    pub follow: bool,
    /// Only commits whose author (`Name <email>`) contains this text, ignoring case.
    pub author: Option<String>,
    /// Only commits with a message line that contains this text, ignoring case.
    pub message: Option<String>,
    /// Follow only the first parent of merges.
    pub first_parent: bool,
    /// Also report the number of commits (cached per commit; unknown when it takes too long, and not
    /// available with an author or message filter).
    pub with_total: bool,
    /// The page (30 commits by default, at most 100).
    pub page: PageRequest,
}

impl ListCommits {
    /// The first page of the history of `rev` of `repo`.
    pub fn new(repo: RepoRef, rev: Option<String>) -> Self {
        Self {
            repo,
            rev,
            exclude: Vec::new(),
            path: None,
            follow: false,
            author: None,
            message: None,
            first_parent: false,
            with_total: false,
            page: PageRequest::first(),
        }
    }
}

/// The number of commits, if it is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Total {
    /// The number of commits of the history asked for.
    pub count: u64,
    /// The number came from the cache.
    pub cached: bool,
}

/// A page of the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitList {
    /// The commit the walk started at (hex), the same on every page.
    pub start: String,
    /// The path the commits of this page were found under; differs from the asked path after a followed
    /// rename.
    pub path: Option<String>,
    /// The commits, newest first.
    pub commits: Page<Commit>,
    /// The number of commits, when asked for and known.
    pub total: Option<Total>,
}

struct Filters {
    exclude: Vec<String>,
    path: Option<String>,
    author: Option<String>,
    message: Option<String>,
}

fn text_filter(field: &'static str, text: &Option<String>) -> Result<Option<String>, Error> {
    let Some(text) = text.as_deref().map(str::trim).filter(|t| !t.is_empty()) else {
        return Ok(None);
    };
    if text.chars().count() > MAX_FILTER {
        return Err(Error::invalid(field, codes::TOO_LONG));
    }
    if text.contains('\0') {
        return Err(Error::invalid(field, codes::INVALID));
    }
    Ok(Some(text.to_owned()))
}

fn filters_of(input: &ListCommits) -> Result<Filters, Error> {
    if input.exclude.len() > MAX_EXCLUDE {
        return Err(Error::invalid("exclude", codes::TOO_LONG));
    }
    let mut exclude = Vec::new();
    for spec in &input.exclude {
        exclude.push(revision_of(Some(spec))?);
    }
    let path = path_of(input.path.as_deref().unwrap_or(""))?;
    let path = (!path.is_empty()).then_some(path);
    if input.follow && path.is_none() {
        return Err(Error::invalid("path", codes::REQUIRED));
    }
    Ok(Filters {
        exclude,
        path,
        author: text_filter("author", &input.author)?,
        message: text_filter("message", &input.message)?,
    })
}

/// Lists the history of a revision a page at a time, newest first (committer date), optionally limited to
/// the commits that change a path, with author and message filters and optional rename following.
///
/// The page has 30 commits unless asked otherwise (at most 100). The cursor is the state of the walk, so deep pages are as fast as the first (see the module docs). The
/// order among commits with the same date is that of the walk and is kept across pages.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision` (`unknown`, `ambiguous`),
/// `exclude`, `path`, `author`, `message`, `cursor`; `DeadlineExceeded`.
pub async fn list_commits(ctx: &Ctx, actor: &Actor, input: ListCommits) -> Result<CommitList, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    list_commits_for(ctx, granted.row().id, input).await
}

/// [`list_commits`] after the caller checked that the actor may read the repository.
pub(crate) async fn list_commits_for(ctx: &Ctx, id: RepoId, input: ListCommits) -> Result<CommitList, Error> {
    let rev = revision_of(input.rev.as_deref())?;
    let filters = filters_of(&input)?;
    let limit = input
        .page
        .limit
        .unwrap_or(DEFAULT_LOG_PAGE)
        .clamp(1, MAX_LOG_PAGE) as usize;
    let print = fingerprint(&[
        &id.get().to_string(),
        &rev,
        &filters.exclude.join("\n"),
        filters.path.as_deref().unwrap_or(""),
        if input.follow { "follow" } else { "" },
        filters.author.as_deref().unwrap_or(""),
        filters.message.as_deref().unwrap_or(""),
        if input.first_parent { "first" } else { "" },
    ]);
    let (resume, start_known) = match &input.page.cursor {
        Some(cursor) => {
            let c: LogCursor = cursor.decode(LOG_LIST)?;
            let invalid = || Error::invalid("cursor", codes::INVALID);
            if c.f != print
                || !is_object_name(&c.s)
                || c.fr.len() > 256
                || c.se.len() > 256
                || c.ex.len() > MAX_EXCLUDE
                || c.fr.iter().chain(&c.ex).chain(&c.se).any(|h| !is_object_name(h))
            {
                return Err(invalid());
            }
            (
                Some(git::LogResume {
                    frontier: c.fr,
                    exclude: c.ex,
                    seen: c.se,
                    path: c.p,
                }),
                Some(c.s),
            )
        }
        None => (None, None),
    };
    let log = ctx
        .repos()
        .log(
            id.get(),
            git::LogQuery {
                rev: rev.clone(),
                exclude: filters.exclude.clone(),
                resume,
                path: filters.path.clone(),
                follow: input.follow,
                author: filters.author.clone(),
                message: filters.message.clone(),
                first_parent: input.first_parent,
                limit,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(id, "list commits", e))?;
    let start = match (start_known, &log.start) {
        (Some(s), _) => s,
        (None, Some(s)) => s.to_hex(),
        (None, None) => return Err(Error::Internal),
    };
    let next_cursor = log.next.map(|next| {
        Cursor::encode(
            LOG_LIST,
            &LogCursor {
                f: print.clone(),
                s: start.clone(),
                fr: next.frontier,
                ex: next.exclude,
                se: next.seen,
                p: next.path,
            },
        )
    });

    let total = if input.with_total && filters.author.is_none() && filters.message.is_none() {
        count_for(ctx, id, &start, &filters.exclude, filters.path.as_deref()).await?
    } else {
        None
    };
    Ok(CommitList {
        start,
        path: log.path,
        commits: Page {
            items: log.items.into_iter().map(|c| Commit::of(c, false)).collect(),
            next_cursor,
        },
        total,
    })
}

/// A branch or tag that contains a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ContainingRef {
    /// `branch` or `tag`.
    pub kind: ContainingKind,
    /// The short name.
    pub name: String,
}

/// Branch or tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainingKind {
    /// A branch.
    Branch,
    /// A tag.
    Tag,
}

/// Input of [`get_commit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GetCommit {
    /// The repository.
    pub repo: RepoRef,
    /// A commit id, branch, tag or `HEAD`; `HEAD` when absent.
    pub rev: Option<String>,
    /// Also find the branches and tags that contain the commit (bounded; see [`CONTAINING_LIMIT`]).
    pub containing: bool,
}

/// A commit with its parents and the references that contain it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitDetails {
    /// The revision as asked for.
    pub revision: ResolvedRevision,
    /// The commit, with its whole message.
    pub commit: Commit,
    /// The message was longer than [`MAX_MESSAGE_BYTES`] and cut.
    pub message_truncated: bool,
    /// The parents in short form.
    pub parents: Vec<CommitSummary>,
    /// Branches, then tags, that contain the commit.
    pub containing: Vec<ContainingRef>,
    /// More references contain the commit than are listed, or not every reference was looked at.
    pub containing_truncated: bool,
    /// The combined commit status, when anything was reported for the commit (E12.3).
    pub status: Option<crate::statuses::CommitStatusSummary>,
}

/// Reads a commit: its message, parents and, on request, the branches and tags that contain it (at most
/// [`CONTAINING_LIMIT`] are reported and [`CONTAINING_SCAN`] references looked at).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision` (`unknown`, `ambiguous`);
/// `DeadlineExceeded`.
pub async fn get_commit(ctx: &Ctx, actor: &Actor, input: GetCommit) -> Result<CommitDetails, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let rev = revision_of(input.rev.as_deref())?;
    let revision = ctx
        .repos()
        .resolve_revision(id.get(), &rev, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(id, "resolve a revision", e))?;
    let details = ctx
        .repos()
        .commit_details(
            id.get(),
            git::GetCommit {
                rev: revision.commit.to_hex(),
                contain_limit: if input.containing { CONTAINING_LIMIT } else { 0 },
                contain_scan: CONTAINING_SCAN,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(id, "read a commit", e))?;
    let mut commit = Commit::of(details.commit, true);
    commit.signature = crate::signing::verify_objects(ctx, id, &[commit.id.clone()])
        .await?
        .into_iter()
        .next()
        .flatten();
    let mut message_truncated = false;
    if let Some(message) = &mut commit.message
        && message.len() > MAX_MESSAGE_BYTES
    {
        let mut cut = MAX_MESSAGE_BYTES;
        while !message.is_char_boundary(cut) {
            cut -= 1;
        }
        message.truncate(cut);
        message_truncated = true;
    }
    let status = crate::statuses::summaries_of_commits(ctx, id, &[commit.id.clone()])
        .await?
        .into_iter()
        .next()
        .flatten();
    Ok(CommitDetails {
        status,
        revision: revision.into(),
        commit,
        message_truncated,
        parents: details.parents.into_iter().map(CommitSummary::from).collect(),
        containing: details
            .containing
            .into_iter()
            .map(|r| ContainingRef {
                kind: match r.kind {
                    git::RefKind::Branch => ContainingKind::Branch,
                    git::RefKind::Tag => ContainingKind::Tag,
                },
                name: r.name,
            })
            .collect(),
        containing_truncated: details.containing_truncated,
    })
}

/// Input of [`count_commits`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountCommits {
    /// The repository.
    pub repo: RepoRef,
    /// The revision whose history is counted; `HEAD` when absent.
    pub rev: Option<String>,
    /// Revisions whose history is left out (`a..b`).
    pub exclude: Vec<String>,
    /// Count only commits that change this path.
    pub path: Option<String>,
}

/// The result of [`count_commits`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitCount {
    /// The commit the revision resolved to (hex).
    pub commit: String,
    /// The number of commits; `None` when counting took longer than the budget (the history is large and
    /// the repository has no commit-graph or bitmap yet).
    pub count: Option<u64>,
    /// The number came from the cache.
    pub cached: bool,
}

/// Counts the commits of a revision (or a range, or the commits that change a path). A count without a
/// range is cached per commit (and path) forever: history below a commit does not change.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision`, `exclude`, `path`;
/// `DeadlineExceeded`. A count that takes too long is `count: None`, not an error.
pub async fn count_commits(ctx: &Ctx, actor: &Actor, input: CountCommits) -> Result<CommitCount, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    let id = granted.row().id;
    let rev = revision_of(input.rev.as_deref())?;
    if input.exclude.len() > MAX_EXCLUDE {
        return Err(Error::invalid("exclude", codes::TOO_LONG));
    }
    let mut exclude = Vec::new();
    for spec in &input.exclude {
        exclude.push(revision_of(Some(spec))?);
    }
    let path = path_of(input.path.as_deref().unwrap_or(""))?;
    let revision = ctx
        .repos()
        .resolve_revision(id.get(), &rev, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(id, "resolve a revision", e))?;
    let commit = revision.commit.to_hex();
    let total = count_for(
        ctx,
        id,
        &commit,
        &exclude,
        (!path.is_empty()).then_some(path.as_str()),
    )
    .await?;
    Ok(CommitCount {
        commit,
        count: total.map(|t| t.count),
        cached: total.is_some_and(|t| t.cached),
    })
}

/// The number of commits of `commit` (hex) with the exclusions and the path; from the cache when there are
/// no exclusions. `None` when the walk takes longer than [`COUNT_TIMEOUT`].
pub(super) async fn count_for(
    ctx: &Ctx,
    id: RepoId,
    commit: &str,
    exclude: &[String],
    path: Option<&str>,
) -> Result<Option<Total>, Error> {
    let key_path = path.unwrap_or("");
    let cacheable = exclude.is_empty();
    if cacheable
        && let Some(count) =
            cove_store::commit_counts::get(ctx.store().reader(), id, commit, key_path).await?
    {
        return Ok(Some(Total { count, cached: true }));
    }
    let found = ctx
        .repos()
        .count_commits(
            id.get(),
            git::CountCommits {
                rev: commit.to_owned(),
                exclude: exclude.to_vec(),
                path: path.map(str::to_owned),
            },
            library_deadline(COUNT_TIMEOUT),
        )
        .await;
    let found = match found {
        Ok(found) => found,
        Err(cove_git::GitError::DeadlineExceeded)
            if crate::deadline::current_deadline().is_none_or(|d| d > std::time::Instant::now()) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(git_error(id, "count commits", e)),
    };
    if cacheable {
        let mut uow = ctx.write(&Actor::System).await?;
        let now = uow.now();
        match cove_store::commit_counts::put(uow.tx(), id, commit, key_path, found.count, now).await {
            Ok(()) => uow.commit().await?,
            Err(StoreError::ForeignKey { .. }) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Some(Total {
        count: found.count,
        cached: false,
    }))
}
