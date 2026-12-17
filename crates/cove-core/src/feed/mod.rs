//! The event feed (E03.13): a durable, ordered log of what happened in the repositories, for agents that
//! follow a forge, and the source the webhooks are cut from (`crate::hooks`). Developer documentation:
//! `docs/dev/event-feed.md`.
//!
//! # Recording
//!
//! `record` runs inside the transaction of the command that caused the event (`UnitOfWork::commit`), so
//! the feed holds exactly what committed, in commit order, and a crash after the commit loses nothing (the
//! events of the bus are in memory only). Events about repositories, issues, pull requests, reviews,
//! pushes, collaborators and commit statuses are recorded; events about accounts, organizations, teams,
//! keys and projects are not (they are not about a repository's activity). The entry stores the kind
//! (`issue.comment_created`), the thread (issue or pull request and its number), the actor and the event as
//! JSON (what `Event` serializes to: ids and names, never texts of users).
//!
//! # Reading
//!
//! [`list_events`] returns the entries after a cursor, oldest first. The cursor is an opaque position: the
//! next call with the cursor of the last answer returns what came after, each entry exactly once. A call
//! without a cursor starts at the oldest entry still kept (entries are kept
//! [`RETENTION`]); `from_now` starts after the newest instead. An answer with no items still returns a
//! cursor to continue from. **Who sees what**: exactly the repositories the actor may read (the same SQL
//! filter as the repository lists); entries of an issue or pull request unit that is switched off are
//! hidden. A token needs `read:repository`.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::WriteTx;
use cove_store::feed::{self as store, FeedRow, NewEntry, Read};
use cove_store::ids::{IssueId, RepoId, UserId};
use serde::Serialize;

use crate::actor::{Actor, ActorRef};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::events::{Envelope, Event, IssueChange};
use crate::page::Cursor;
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// How long entries are kept; the maintenance task deletes older ones.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);

const FEED_CURSOR: &str = "event_feed";

/// What an event is about, for the feed and for subscribers of resources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Subject {
    /// The repository.
    pub repository: RepoId,
    /// The issue or pull request, with its number, when the event is about one.
    pub thread: Option<(IssueId, i64)>,
}

impl Subject {
    fn repo(repository: RepoId) -> Option<Self> {
        Some(Self {
            repository,
            thread: None,
        })
    }

    fn of_thread(change: &IssueChange) -> Option<Self> {
        Some(Self {
            repository: change.repository,
            thread: Some((change.issue, change.number)),
        })
    }
}

/// What the feed holds about an event: the repository and the thread, or `None` for an event that is not
/// about a repository's activity.
pub fn subject(event: &Event) -> Option<Subject> {
    use Event as E;
    match event {
        E::RepositoryCreated(e) => Subject::repo(e.repository),
        E::RepositoryUpdated(e) => Subject::repo(e.repository),
        E::RepositoryVisibilityChanged(e) => Subject::repo(e.repository),
        E::RepositoryArchived(e) | E::RepositoryUnarchived(e) => Subject::repo(e.repository),
        E::RepositoryDeleted(e) => Subject::repo(e.repository),
        E::RepositoryPushed(e) => Subject::repo(e.repository),
        E::RepositoryTransferred(e) => Subject::repo(e.repository),
        E::CollaboratorAdded(e) => Subject::repo(e.repository),
        E::CollaboratorChanged(e) => Subject::repo(e.repository),
        E::CollaboratorRemoved(e) => Subject::repo(e.repository),
        E::CommitStatusChanged(e) => Subject::repo(e.repository),
        E::PackageCreated(e) | E::PackageDeleted(e) => e.repository.and_then(Subject::repo),
        E::ReleasePublished(e) | E::ReleaseUpdated(e) | E::ReleaseDeleted(e) => Subject::repo(e.repository),
        E::IssueOpened(e)
        | E::IssueReopened(e)
        | E::IssuePinned(e)
        | E::IssueUnpinned(e)
        | E::IssueUnlocked(e) => Subject::of_thread(e),
        E::IssueEdited(e) => Subject::of_thread(&e.issue),
        E::IssueClosed(e) => Subject::of_thread(&e.issue),
        E::IssueLocked(e) => Subject::of_thread(&e.issue),
        E::IssueCommentCreated(e) | E::IssueCommentEdited(e) | E::IssueCommentDeleted(e) => {
            Subject::of_thread(&e.issue)
        }
        E::IssueLabelAdded(e) | E::IssueLabelRemoved(e) => Subject::of_thread(&e.issue),
        E::IssueMilestoneChanged(e) => Subject::of_thread(&e.issue),
        E::IssueAssigned(e) | E::IssueUnassigned(e) => Subject::of_thread(&e.issue),
        E::PullRequestHeadMoved(e) => Subject::of_thread(&e.issue),
        E::PullRequestMerged(e) => Subject::of_thread(&e.issue),
        E::PullReviewSubmitted(e) => Subject::of_thread(&e.issue),
        E::PullReviewDismissed(e) => Subject::of_thread(&e.issue),
        E::PullReviewRequested(e) | E::PullReviewRequestRemoved(e) => Subject::of_thread(&e.issue),
        E::PullThreadReplied(e) | E::PullThreadResolved(e) | E::PullThreadReopened(e) => {
            Subject::of_thread(&e.issue)
        }
        _ => None,
    }
}

fn actor_parts(actor: ActorRef) -> (&'static str, Option<UserId>) {
    match actor {
        ActorRef::Anonymous => ("anonymous", None),
        ActorRef::System => ("system", None),
        ActorRef::User { user } => ("user", Some(user)),
        ActorRef::Token { user, .. } => ("token", Some(user)),
        ActorRef::DeployKey { .. } => ("deploy_key", None),
    }
}

/// An entry that was recorded.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Recorded {
    /// Its `seq`.
    pub(crate) seq: i64,
    /// An active webhook could apply to its repository.
    pub(crate) hooked: bool,
}

/// Writes the feed entry of an event, in the transaction of the command (called by `UnitOfWork::commit`
/// for every event). `None`: the event is not recorded, or its repository is gone.
pub(crate) async fn record(
    tx: &mut WriteTx,
    actor: ActorRef,
    now: Timestamp,
    event: &Event,
) -> Result<Option<Recorded>, cove_store::StoreError> {
    let Some(subject) = subject(event) else {
        return Ok(None);
    };
    let data = match serde_json::to_string(event) {
        Ok(data) => data,
        Err(error) => {
            tracing::error!(%error, kind = event.kind(), "cannot serialize an event for the feed");
            return Ok(None);
        }
    };
    let (actor_kind, actor_user) = actor_parts(actor);
    let seq = store::insert(
        tx,
        &NewEntry {
            repository: subject.repository,
            kind: event.kind(),
            thread: subject.thread,
            actor_kind,
            actor_user,
            data: &data,
            now,
        },
    )
    .await?;
    Ok(seq.map(|(seq, hooked)| Recorded { seq, hooked }))
}

/// The repository of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FeedRepository {
    /// The id.
    pub id: RepoId,
    /// The owner's name.
    pub owner: String,
    /// The repository's name (at the time of reading).
    pub name: String,
}

/// The thread an entry is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FeedThread {
    /// `issue` or `pull_request`.
    pub kind: ThreadKind,
    /// Its number in the repository.
    pub number: i64,
}

/// Issue or pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadKind {
    /// An issue.
    Issue,
    /// A pull request.
    PullRequest,
}

impl ThreadKind {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::PullRequest => "pull_request",
        }
    }

    /// The kind of a name.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "issue" => Some(Self::Issue),
            "pull_request" => Some(Self::PullRequest),
            _ => None,
        }
    }
}

/// Who caused an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FeedActor {
    /// `anonymous`, `system`, `user`, `token` or `deploy_key`.
    pub kind: String,
    /// The user behind a user or a token.
    pub user: Option<FeedUser>,
}

/// A user in the feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FeedUser {
    /// The id.
    pub id: UserId,
    /// The name (at the time of reading); empty when the account is gone.
    pub name: String,
}

/// One entry of the feed.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct FeedItem {
    /// The position; the cursor of a read is derived from the last item's.
    pub seq: i64,
    /// The kind of the event (`repository.pushed`, `issue.opened`, `commit_status.changed`, ...).
    pub kind: String,
    /// The repository.
    pub repository: FeedRepository,
    /// The issue or pull request, when the event is about one.
    pub thread: Option<FeedThread>,
    /// Who caused it.
    pub actor: FeedActor,
    /// When it happened.
    pub at: Timestamp,
    /// The event itself: its type and the ids it names.
    pub event: serde_json::Value,
}

impl FeedItem {
    fn from_row(row: FeedRow) -> Result<Self, Error> {
        let event = serde_json::from_str(&row.data).map_err(|error| {
            tracing::error!(%error, seq = row.seq, "a feed entry holds invalid JSON");
            Error::Internal
        })?;
        let thread = match (
            row.thread_kind.as_deref().and_then(ThreadKind::parse),
            row.thread_number,
        ) {
            (Some(kind), Some(number)) => Some(FeedThread { kind, number }),
            _ => None,
        };
        Ok(Self {
            seq: row.seq,
            kind: row.kind,
            repository: FeedRepository {
                id: row.repository_id,
                owner: row.owner_name,
                name: row.repository_name,
            },
            thread,
            actor: FeedActor {
                kind: row.actor_kind,
                user: row.actor_user_id.map(|id| FeedUser {
                    id,
                    name: row.actor_name.unwrap_or_default(),
                }),
            },
            at: row.created_at,
            event,
        })
    }
}

/// What [`list_events`] reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadFeed {
    /// Where to continue: the `cursor` of the previous answer. Absent: the start (or, with `from_now`, the
    /// end).
    pub cursor: Option<Cursor>,
    /// Start after the newest entry instead of at the oldest (only without a `cursor`): the answer has no
    /// items and a cursor to poll from.
    pub from_now: bool,
    /// Only this repository.
    pub repository: Option<RepoRef>,
    /// Only this issue or pull request of `repository` (needs `repository`).
    pub thread: Option<(ThreadKind, i64)>,
    /// Only these kinds (`issue.opened`); at most [`KINDS_MAX`]; empty: all.
    pub kinds: Vec<String>,
    /// How many entries at most: 1 to [`LIMIT_MAX`] (default [`LIMIT_DEFAULT`]).
    pub limit: Option<u32>,
}

/// The most kinds one read may ask for.
pub const KINDS_MAX: usize = 20;
/// The default number of entries of a read.
pub const LIMIT_DEFAULT: u32 = 50;
/// The most entries of a read.
pub const LIMIT_MAX: u32 = 100;

/// An answer of [`list_events`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct FeedBatch {
    /// The entries, oldest first.
    pub items: Vec<FeedItem>,
    /// Where to continue: pass it to the next read. Set even when `items` is empty.
    #[serde(skip)]
    pub cursor: Cursor,
    /// More entries are waiting right now: read again without delay.
    pub has_more: bool,
}

/// Reads the feed after a cursor (see the module documentation).
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without `read:repository`); `NotFound` (the repository
/// is not readable); `Invalid` on `cursor`, `kinds` (`too_long`, `invalid`), `thread` (`required`: a thread
/// needs a repository) and `limit` (`out_of_range`).
pub async fn list_events(ctx: &Ctx, actor: &Actor, input: ReadFeed) -> Result<FeedBatch, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let limit = match input.limit {
        None => LIMIT_DEFAULT,
        Some(limit) if (1..=LIMIT_MAX).contains(&limit) => limit,
        Some(_) => return Err(Error::invalid("limit", codes::OUT_OF_RANGE)),
    };
    if input.kinds.len() > KINDS_MAX {
        return Err(Error::invalid("kinds", codes::TOO_LONG));
    }
    if input.kinds.iter().any(|kind| {
        kind.is_empty()
            || kind.len() > 64
            || !kind
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_')
    }) {
        return Err(Error::invalid("kinds", codes::INVALID));
    }
    if input.thread.is_some() && input.repository.is_none() {
        return Err(Error::invalid("thread", codes::REQUIRED));
    }
    let repository = match &input.repository {
        Some(repo) => {
            let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
            let granted = resolver
                .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
                .await?;
            Some(granted.row().id)
        }
        None => None,
    };
    let after = match &input.cursor {
        Some(cursor) => cursor.decode::<i64>(FEED_CURSOR)?,
        None if input.from_now => {
            let last = store::last_seq(ctx.store().reader()).await?;
            return Ok(FeedBatch {
                items: Vec::new(),
                cursor: Cursor::encode(FEED_CURSOR, &last),
                has_more: false,
            });
        }
        None => 0,
    };
    let thread = input.thread.map(|(kind, number)| (kind.as_str(), number));
    let rows = store::read(
        ctx.store().reader(),
        &Read {
            visible: listing.visible,
            only: listing.only.as_deref(),
            after,
            repository,
            thread,
            kinds: &input.kinds,
            limit: limit + 1,
        },
    )
    .await?;
    let has_more = rows.len() > limit as usize;
    let items = rows
        .into_iter()
        .take(limit as usize)
        .map(FeedItem::from_row)
        .collect::<Result<Vec<_>, Error>>()?;
    // An empty answer continues from where this read started. When entries were skipped because the actor
    // may not see them, the next read scans them again; that is bounded by the retention.
    let position = items.last().map_or(after, |item| item.seq);
    Ok(FeedBatch {
        items,
        cursor: Cursor::encode(FEED_CURSOR, &position),
        has_more,
    })
}

/// Deletes the entries older than [`RETENTION`]; returns how many (called by the maintenance task).
pub async fn purge(ctx: &Ctx) -> Result<u64, Error> {
    let before = Timestamp::from_unix_millis(ctx.now().as_unix_millis() - RETENTION.as_millis() as i64);
    let mut tx = ctx.store().write().await?;
    let removed = store::purge(&mut tx, before).await?;
    tx.commit().await?;
    Ok(removed)
}

/// What a delivered event touches, for watchers of resources: the repository and the thread. `None` for an
/// event that is not about a repository.
pub fn subject_of(envelope: &Envelope) -> Option<Subject> {
    subject(&envelope.event)
}
