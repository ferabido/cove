//! The notification inbox of the signed-in user (E13.2).
//!
//! | Function | What |
//! |---|---|
//! | [`list_notifications`] | the entries, newest first, filtered by state, repository and kind, cursor pages |
//! | [`get_notification_counts`] | the unread and pinned counters, and the unread entries per repository |
//! | [`mark_notifications_read`] | mark as read: some entries, a repository's, or everything up to a time |
//! | [`mark_issue_read`] | mark the entry of one issue as read (the web does it on a visit) |
//! | [`set_notification_pinned`] | pin or unpin an entry |
//!
//! An entry exists once per user and thread and is updated by later events (see `fanout.rs`). It is
//! **unread** until marked read, and **unread again** when a new event touches it; **pinned** is a flag of
//! its own that the user sets and that survives reading.
//!
//! **Visibility.** A list shows an entry only while the user may still read its repository (the SQL filter
//! of the repository lists, plus the issues switch): losing access hides the entries without deleting them.
//! The counters are plain counts of the user's own rows and may therefore still count such entries until
//! they are marked read. Nothing here is visible to anybody but the inbox's owner.
//!
//! **Cost.** A list is one query (plus one to resolve a repository filter), the counters one or two, a
//! mark one, whatever the size of the inbox; the partial indexes of migration 0050 serve them.

use cove_store::Timestamp;
use cove_store::ids::{CommentId, IssueId, NotificationId, RepoId, UserId};
use cove_store::notifications::{self as store, EntryRow, InboxFilter, ReadSelection};
use serde::Serialize;

use super::{Reason, member};
use crate::actor::{Access, Actor};
use crate::codes;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::{IssueKind, IssueRef, read_issue};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;
use crate::repos::access::{self, Db, Wanted};

/// The kinds of event an entry can be about (`Notification::kind`), also the values of the filter.
pub const KINDS: [&str; 6] = [
    "issue.opened",
    "issue.comment_created",
    "issue.closed",
    "issue.reopened",
    "issue.assigned",
    "user.mentioned",
];

/// The most entries one call of [`mark_notifications_read`] names.
pub const MARK_IDS_MAX: usize = 100;

/// Which entries a list shows by their state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationState {
    /// Not read yet (the default).
    #[default]
    Unread,
    /// Read, pinned or not.
    Read,
    /// Pinned, read or not.
    Pinned,
    /// Every entry.
    All,
}

impl NotificationState {
    /// The JSON form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unread => "unread",
            Self::Read => "read",
            Self::Pinned => "pinned",
            Self::All => "all",
        }
    }

    /// The state named `text`; `None` for any other.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Unread, Self::Read, Self::Pinned, Self::All]
            .into_iter()
            .find(|state| state.as_str() == text)
    }
}

/// What [`list_notifications`] shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationFilter {
    /// By state; unread when not given.
    pub state: NotificationState,
    /// Only the entries of this repository.
    pub repository: Option<RepoRef>,
    /// Only entries whose latest event is of this kind, one of [`KINDS`].
    pub kind: Option<String>,
}

/// An entry of the inbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Notification {
    /// The entry's id.
    pub id: NotificationId,
    /// The repository.
    pub repository: RepoId,
    /// The repository owner's name.
    pub owner: String,
    /// The repository's name.
    pub repository_name: String,
    /// The issue (or pull request).
    pub issue: IssueId,
    /// Its number in the repository.
    pub number: i64,
    /// Whether it is an issue or a pull request.
    pub thread: IssueKind,
    /// Its title (user content).
    pub title: String,
    /// The issue is closed.
    pub closed: bool,
    /// Not read yet.
    pub unread: bool,
    /// Pinned.
    pub pinned: bool,
    /// The kind of the latest event, one of [`KINDS`].
    pub kind: String,
    /// Why the user got the latest event.
    pub reason: Reason,
    /// Who caused the latest event; `None`: the server, or an account that is gone.
    pub actor: Option<NotificationActor>,
    /// The comment of the latest event.
    pub comment: Option<CommentId>,
    /// When the entry was first made.
    pub created_at: Timestamp,
    /// When the latest event happened.
    pub updated_at: Timestamp,
}

/// Who caused the event of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NotificationActor {
    /// The user.
    pub id: UserId,
    /// Their name.
    pub name: String,
}

impl Notification {
    fn from_row(row: EntryRow) -> Result<Notification, Error> {
        let reason = Reason::parse(&row.reason).ok_or_else(|| {
            tracing::error!(reason = %row.reason, "unknown notification reason in the database");
            Error::Internal
        })?;
        Ok(Notification {
            id: row.id,
            repository: row.repository_id,
            owner: row.owner_name,
            repository_name: row.repository_name,
            issue: row.issue_id,
            number: row.number,
            thread: IssueKind::from_db(&row.issue_kind)?,
            title: row.title,
            closed: row.is_closed,
            unread: row.unread,
            pinned: row.pinned,
            kind: row.kind,
            reason,
            actor: row
                .actor_id
                .zip(row.actor_name)
                .map(|(id, name)| NotificationActor { id, name }),
            comment: row.comment_id,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// The actor's inbox, newest event first, one page at a time.
///
/// Errors: `Unauthenticated`, `Forbidden`; `NotFound` (the repository of the filter may not be seen);
/// `Invalid` on `cursor` and on `kind`.
pub async fn list_notifications(
    ctx: &Ctx,
    actor: &Actor,
    filter: NotificationFilter,
    page: PageRequest,
) -> Result<Page<Notification>, Error> {
    let user = member(actor, Access::Read)?;
    if filter.kind.as_deref().is_some_and(|kind| !KINDS.contains(&kind)) {
        return Err(Error::invalid("kind", codes::INVALID));
    }
    let after = page
        .cursor
        .as_ref()
        .map(|cursor| {
            cursor
                .decode::<(i64, i64)>("notifications")
                .map(|(at, id)| (Timestamp::from_unix_millis(at), NotificationId::new(id)))
        })
        .transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let repository = match &filter.repository {
        Some(repo) => Some(readable_repository(ctx, &mut resolver, repo).await?),
        None => None,
    };
    let listing = resolver.listing()?;
    let (unread, pinned) = match filter.state {
        NotificationState::Unread => (Some(true), false),
        NotificationState::Read => (Some(false), false),
        NotificationState::Pinned => (None, true),
        NotificationState::All => (None, false),
    };
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        &InboxFilter {
            user,
            visible: listing.visible,
            only: listing.only.as_deref(),
            unread,
            pinned,
            repository,
            kind: filter.kind.as_deref(),
            after,
            limit: limit + 1,
        },
    )
    .await?;
    let rows = rows
        .into_iter()
        .map(Notification::from_row)
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        rows,
        limit,
        |last| {
            Cursor::encode(
                "notifications",
                &(last.updated_at.as_unix_millis(), last.id.get()),
            )
        },
        |item| item,
    ))
}

/// The id of a repository the actor may read.
async fn readable_repository(
    ctx: &Ctx,
    resolver: &mut access::Resolver<'_>,
    repo: &RepoRef,
) -> Result<RepoId, Error> {
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(granted.row().id)
}

/// The unread entries of one repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CountsByRepository {
    /// The repository.
    pub repository: RepoId,
    /// The owner's name.
    pub owner: String,
    /// The repository's name.
    pub name: String,
    /// Unread entries.
    pub unread: i64,
}

/// The counters of an inbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct NotificationCounts {
    /// Entries not read yet.
    pub unread: i64,
    /// Pinned entries.
    pub pinned: i64,
    /// The repositories with the most unread entries (at most [`REPOSITORIES_MAX`]); empty unless asked.
    pub repositories: Vec<CountsByRepository>,
}

/// The most repositories [`get_notification_counts`] lists.
pub const REPOSITORIES_MAX: u32 = 20;

/// The actor's counters: one query, or two with `by_repository` (the repositories with the most unread
/// entries). This is what a header badge asks for.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn get_notification_counts(
    ctx: &Ctx,
    actor: &Actor,
    by_repository: bool,
) -> Result<NotificationCounts, Error> {
    let user = member(actor, Access::Read)?;
    let counts = store::counts(ctx.store().reader(), user).await?;
    let repositories = if by_repository && counts.unread > 0 {
        store::unread_by_repository(ctx.store().reader(), user, REPOSITORIES_MAX)
            .await?
            .into_iter()
            .map(|row| CountsByRepository {
                repository: row.repository_id,
                owner: row.owner_name,
                name: row.name,
                unread: row.unread,
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(NotificationCounts {
        unread: counts.unread,
        pinned: counts.pinned,
        repositories,
    })
}

/// What [`mark_notifications_read`] marks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkRead {
    /// These entries (at most [`MARK_IDS_MAX`]); ids that are not the actor's are ignored.
    Ids(Vec<NotificationId>),
    /// Every entry of a repository.
    Repository(RepoRef),
    /// Every entry whose latest event is at or before this time (pass now for the whole inbox).
    Before(Timestamp),
}

/// Marks entries as read; returns how many were unread. Marking what is read already counts nothing.
///
/// Errors: `Unauthenticated`, `Forbidden`; `NotFound` (the repository may not be seen); `Invalid` on `ids`
/// (empty, or more than [`MARK_IDS_MAX`]).
pub async fn mark_notifications_read(ctx: &Ctx, actor: &Actor, what: MarkRead) -> Result<u64, Error> {
    let user = member(actor, Access::Write)?;
    let selection = match &what {
        MarkRead::Ids(ids) => {
            if ids.is_empty() || ids.len() > MARK_IDS_MAX {
                return Err(Error::invalid("ids", codes::OUT_OF_RANGE));
            }
            None
        }
        MarkRead::Repository(repo) => {
            let mut resolver = access::Resolver::new(ctx, actor);
            Some(ReadSelection::Repository(
                readable_repository(ctx, &mut resolver, repo).await?,
            ))
        }
        MarkRead::Before(at) => Some(ReadSelection::Before(*at)),
    };
    let mut uow = ctx.write(actor).await?;
    let marked = match (&what, selection) {
        (MarkRead::Ids(ids), _) => store::mark_read(uow.tx(), user, &ReadSelection::Ids(ids)).await?,
        (_, Some(selection)) => store::mark_read(uow.tx(), user, &selection).await?,
        (_, None) => 0,
    };
    uow.commit().await?;
    Ok(marked)
}

/// Marks the entry of an issue as read, when there is an unread one; returns whether it did. The issue
/// must be readable: nothing is revealed about an issue the actor may not see.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn mark_issue_read(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<bool, Error> {
    let user = member(actor, Access::Write)?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    if !store::has_unread_for_issue(ctx.store().reader(), user, row.id).await? {
        return Ok(false);
    }
    let mut uow = ctx.write(actor).await?;
    let marked = store::mark_read(uow.tx(), user, &ReadSelection::Issue(row.id)).await?;
    uow.commit().await?;
    Ok(marked > 0)
}

/// Marks the actor's entry of a thread as read, for a page that has authorized the issue already (the issue
/// page: a visit reads the entry). One read query when nothing is unread, which is the usual case; it
/// touches only the actor's own entry and reveals nothing about the issue.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn mark_thread_read(ctx: &Ctx, actor: &Actor, issue: IssueId) -> Result<bool, Error> {
    let user = member(actor, Access::Write)?;
    if !store::has_unread_for_issue(ctx.store().reader(), user, issue).await? {
        return Ok(false);
    }
    let mut uow = ctx.write(actor).await?;
    let marked = store::mark_read(uow.tx(), user, &ReadSelection::Issue(issue)).await?;
    uow.commit().await?;
    Ok(marked > 0)
}

/// Pins or unpins an entry of the actor's inbox.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (no such entry of the actor's).
pub async fn set_notification_pinned(
    ctx: &Ctx,
    actor: &Actor,
    id: NotificationId,
    pinned: bool,
) -> Result<(), Error> {
    let user = member(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    if !store::set_pinned(uow.tx(), user, id, pinned).await? {
        return Err(Error::NotFound);
    }
    uow.commit().await?;
    Ok(())
}
