//! The `notifications` toolset (E13.1, E13.2): the inbox of the signed-in user and the watch and
//! subscription controls. The rules (who is notified, what may be read) are in `cove_core::notifications`;
//! the tools translate. Titles are user content and returned as [`Untrusted`].
//!
//! Listing the inbox needs `read:notification` and `read:repository` (it shows only repositories the
//! token may read); changing needs `write:notification`.

use cove_core::issues::IssueRef;
use cove_core::notifications::{
    self, IssueSubscription, MarkRead, Notification, NotificationFilter, NotificationState,
    SubscriptionState, WatchLevel, WatchStatus, WatchedRepository,
};
use cove_core::repos::RepoRef;
use cove_core::{Access, NotificationId, Scope, ScopeCategory, Timestamp, codes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::shared::RepositoryArg;
use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Notification)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Notification)];

/// The most bytes of a title in a result.
const TITLE_BYTES: usize = 300;

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "notifications",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    LIST_NOTIFICATIONS,
    "list_notifications",
    "List notifications",
    "List your notification inbox, newest event first, one page at a time. state is unread (default), read, pinned or all; narrow by repository or by kind of the latest event (issue.opened, issue.comment_created, issue.closed, issue.reopened, issue.assigned, user.mentioned). Each entry is one issue: a new event on it updates the entry and makes it unread again.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    GET_NOTIFICATION_COUNTS,
    "get_notification_counts",
    "Get notification counts",
    "Count your unread and pinned notifications; with by_repository also the repositories with the most unread ones. Cheap: use it before listing.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    MARK_NOTIFICATIONS_READ,
    "mark_notifications_read",
    "Mark notifications as read",
    "Mark notifications as read: give exactly one of ids (entry ids from list_notifications, at most 100), repository, before (an RFC 3339 time: everything whose latest event is at or before it) or all (true: the whole inbox). Returns how many were unread. Marking what is read does nothing.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    PIN_NOTIFICATION,
    "pin_notification",
    "Pin a notification",
    "Pin an entry of your inbox so it stays on the pinned list, read or not.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    UNPIN_NOTIFICATION,
    "unpin_notification",
    "Unpin a notification",
    "Take the pin off an entry of your inbox.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    WATCH_REPOSITORY,
    "watch_repository",
    "Watch a repository",
    "Set how you follow a repository: all (every new issue, comment, close and reopen), participating (the default: only what you take part in or are addressed by) or ignoring (nothing, not even mentions). Returns your level and how many watch everything.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    GET_WATCH_STATUS,
    "get_watch_status",
    "Get the watch status",
    "Show how you follow a repository and, with number, whether you follow that issue (following, muted or not following, why, and whether a comment by someone else would notify you now).",
    Effect::Read,
    READ_SCOPES
);
spec!(
    LIST_WATCHED_REPOSITORIES,
    "list_watched_repositories",
    "List watched repositories",
    "List the repositories you chose a level for (all or ignoring; participating is the default and has no list), by repository id, only those you may still read.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    SUBSCRIBE_ISSUE,
    "subscribe_issue",
    "Subscribe to an issue",
    "Follow an issue or pull request: comments, closes and reopens notify you from now on. Authors, commenters, mentioned and assigned users follow automatically unless they muted it.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    UNSUBSCRIBE_ISSUE,
    "unsubscribe_issue",
    "Unsubscribe from an issue",
    "Mute an issue or pull request: only a mention or an assignment of you notifies you, even if you watch the repository.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_NOTIFICATIONS, list_notifications)
        .add(GET_NOTIFICATION_COUNTS, get_notification_counts)
        .add(MARK_NOTIFICATIONS_READ, mark_notifications_read)
        .add(PIN_NOTIFICATION, pin_notification)
        .add(UNPIN_NOTIFICATION, unpin_notification)
        .add(WATCH_REPOSITORY, watch_repository)
        .add(GET_WATCH_STATUS, get_watch_status)
        .add(LIST_WATCHED_REPOSITORIES, list_watched_repositories)
        .add(SUBSCRIBE_ISSUE, subscribe_issue)
        .add(UNSUBSCRIBE_ISSUE, unsubscribe_issue);
}

// ---------------------------------------------------------------------------------------------------
// Arguments

// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateArg {
    Unread,
    Read,
    Pinned,
    All,
}

impl From<StateArg> for NotificationState {
    fn from(state: StateArg) -> NotificationState {
        match state {
            StateArg::Unread => NotificationState::Unread,
            StateArg::Read => NotificationState::Read,
            StateArg::Pinned => NotificationState::Pinned,
            StateArg::All => NotificationState::All,
        }
    }
}

// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LevelArg {
    All,
    Participating,
    Ignoring,
}

impl From<LevelArg> for WatchLevel {
    fn from(level: LevelArg) -> WatchLevel {
        match level {
            LevelArg::All => WatchLevel::All,
            LevelArg::Participating => WatchLevel::Participating,
            LevelArg::Ignoring => WatchLevel::Ignoring,
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Output

/// An entry of the inbox.
#[derive(Debug, Serialize, JsonSchema)]
pub struct NotificationView {
    /// The entry's id (for mark_notifications_read and pin_notification).
    pub id: i64,
    /// The repository's id.
    pub repository_id: i64,
    /// The repository's owner.
    pub owner: String,
    /// The repository's name.
    pub repository: String,
    /// The issue's number in the repository.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub thread: &'static str,
    /// The title (user content).
    pub title: Untrusted,
    /// The issue is closed.
    pub closed: bool,
    /// Not read yet.
    pub unread: bool,
    /// Pinned.
    pub pinned: bool,
    /// The kind of the latest event.
    pub kind: String,
    /// Why you got it: `mentioned`, `assigned`, `subscribed` or `watching`.
    pub reason: &'static str,
    /// Who caused the latest event, by user name; absent for the server or an account that is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// The comment of the latest event, when it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<i64>,
    /// When the entry was first made (RFC 3339, UTC).
    pub created_at: String,
    /// When the latest event happened (RFC 3339, UTC).
    pub updated_at: String,
}

impl ToolOutput for NotificationView {}

impl From<Notification> for NotificationView {
    fn from(n: Notification) -> NotificationView {
        NotificationView {
            id: n.id.get(),
            repository_id: n.repository.get(),
            owner: n.owner,
            repository: n.repository_name,
            number: n.number,
            thread: match n.thread {
                cove_core::issues::IssueKind::Issue => "issue",
                _ => "pull_request",
            },
            title: Untrusted::bounded(&n.title, TITLE_BYTES),
            closed: n.closed,
            unread: n.unread,
            pinned: n.pinned,
            kind: n.kind,
            reason: reason_name(n.reason),
            actor: n.actor.map(|actor| actor.name),
            comment: n.comment.map(|comment| comment.get()),
            created_at: n.created_at.to_string(),
            updated_at: n.updated_at.to_string(),
        }
    }
}

fn reason_name(reason: notifications::Reason) -> &'static str {
    reason.as_str()
}

/// The unread entries of one repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RepositoryCountView {
    /// The repository's id.
    pub repository_id: i64,
    /// The owner.
    pub owner: String,
    /// The repository's name.
    pub repository: String,
    /// Unread entries.
    pub unread: i64,
}

/// The counters of the inbox.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CountsView {
    /// Entries not read yet.
    pub unread: i64,
    /// Pinned entries.
    pub pinned: i64,
    /// With by_repository: the repositories with the most unread entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositoryCountView>,
}

impl ToolOutput for CountsView {}

/// The result of mark_notifications_read.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MarkedView {
    /// How many entries were unread and are read now.
    pub marked: u64,
}

impl ToolOutput for MarkedView {}

/// The result of pin_notification and unpin_notification.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PinnedView {
    /// The entry.
    pub id: i64,
    /// Whether it is pinned now.
    pub pinned: bool,
}

impl ToolOutput for PinnedView {}

/// How you follow one issue.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SubscriptionView {
    /// The issue's number.
    pub number: i64,
    /// `following`, `muted` or `not_following`.
    pub state: &'static str,
    /// Why the subscription exists: `manual`, `author`, `commenter`, `mentioned`, `assigned` or `reviewer`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Your level on the repository.
    pub watch: &'static str,
    /// Whether a comment by someone else would notify you now.
    pub notified: bool,
    /// How many users follow the issue.
    pub subscribers: i64,
}

impl ToolOutput for SubscriptionView {}

impl From<IssueSubscription> for SubscriptionView {
    fn from(s: IssueSubscription) -> SubscriptionView {
        SubscriptionView {
            number: s.number,
            state: match s.state {
                SubscriptionState::Following => "following",
                SubscriptionState::Muted => "muted",
                SubscriptionState::NotFollowing => "not_following",
            },
            source: s.source,
            watch: s.watch.as_str(),
            notified: s.notified,
            subscribers: s.subscribers,
        }
    }
}

/// How you follow a repository (and one of its issues).
#[derive(Debug, Serialize, JsonSchema)]
pub struct WatchView {
    /// The repository's id.
    pub repository_id: i64,
    /// The owner.
    pub owner: String,
    /// The repository's name.
    pub repository: String,
    /// Your level: `all`, `participating` or `ignoring`.
    pub level: &'static str,
    /// How many users watch everything of the repository.
    pub watchers: i64,
    /// With number: how you follow that issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<SubscriptionView>,
}

impl ToolOutput for WatchView {}

impl From<WatchStatus> for WatchView {
    fn from(status: WatchStatus) -> WatchView {
        WatchView {
            repository_id: status.repository.get(),
            owner: status.owner,
            repository: status.name,
            level: status.level.as_str(),
            watchers: status.watchers,
            issue: None,
        }
    }
}

/// A repository you chose a level for.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WatchedView {
    /// The repository's id.
    pub repository_id: i64,
    /// The owner.
    pub owner: String,
    /// The repository's name.
    pub repository: String,
    /// `all` or `ignoring`.
    pub level: &'static str,
    /// When you chose it (RFC 3339, UTC).
    pub since: String,
}

impl From<WatchedRepository> for WatchedView {
    fn from(watched: WatchedRepository) -> WatchedView {
        WatchedView {
            repository_id: watched.repository.get(),
            owner: watched.owner,
            repository: watched.name,
            level: watched.level.as_str(),
            since: watched.since.to_string(),
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Tools

/// Input of `list_notifications`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListNotificationsInput {
    /// `unread` (default), `read`, `pinned` or `all`.
    #[serde(default)]
    pub state: Option<StateArg>,
    /// Only this repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// Only entries whose latest event is of this kind, for example `issue.comment_created`.
    #[serde(default)]
    pub kind: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most entries on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_notifications(
    call: ToolCall,
    input: ListNotificationsInput,
) -> Result<Listing<NotificationView>, ToolError> {
    let filter = NotificationFilter {
        state: input.state.map(NotificationState::from).unwrap_or_default(),
        repository: input.repository.map(RepoRef::from),
        kind: input.kind,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| notifications::list_notifications(call.ctx(), call.actor(), filter.clone(), page),
        NotificationView::from,
    )
    .await
}

/// Input of `get_notification_counts`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetCountsInput {
    /// Also list the repositories with the most unread entries.
    #[serde(default)]
    pub by_repository: Option<bool>,
}

async fn get_notification_counts(call: ToolCall, input: GetCountsInput) -> Result<CountsView, ToolError> {
    let counts = notifications::get_notification_counts(
        call.ctx(),
        call.actor(),
        input.by_repository.unwrap_or(false),
    )
    .await?;
    Ok(CountsView {
        unread: counts.unread,
        pinned: counts.pinned,
        repositories: counts
            .repositories
            .into_iter()
            .map(|row| RepositoryCountView {
                repository_id: row.repository.get(),
                owner: row.owner,
                repository: row.name,
                unread: row.unread,
            })
            .collect(),
    })
}

/// Input of `mark_notifications_read`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkReadInput {
    /// Exactly one of ids, repository, before and all. Entry ids from list_notifications, at most 100.
    #[serde(default)]
    pub ids: Option<Vec<i64>>,
    /// Every entry of this repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// Every entry whose latest event is at or before this time (RFC 3339).
    #[serde(default)]
    pub before: Option<String>,
    /// `true`: the whole inbox.
    #[serde(default)]
    pub all: Option<bool>,
}

async fn mark_notifications_read(call: ToolCall, input: MarkReadInput) -> Result<MarkedView, ToolError> {
    let given = [
        input.ids.is_some(),
        input.repository.is_some(),
        input.before.is_some(),
        input.all == Some(true),
    ]
    .into_iter()
    .filter(|given| *given)
    .count();
    if given != 1 {
        return Err(ToolError::invalid("ids", codes::REQUIRED)
            .with_message("Give exactly one of ids, repository, before and all."));
    }
    let what = if let Some(ids) = input.ids {
        MarkRead::Ids(ids.into_iter().map(NotificationId::new).collect())
    } else if let Some(repository) = input.repository {
        MarkRead::Repository(RepoRef::from(repository))
    } else if let Some(before) = input.before {
        let at: Timestamp = before
            .parse()
            .map_err(|_| ToolError::invalid("before", codes::INVALID))?;
        MarkRead::Before(at)
    } else {
        MarkRead::Before(call.ctx().now())
    };
    let marked = notifications::mark_notifications_read(call.ctx(), call.actor(), what).await?;
    Ok(MarkedView { marked })
}

/// Input of `pin_notification` and `unpin_notification`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotificationIdInput {
    /// The entry's id, from list_notifications.
    pub id: i64,
}

async fn pin_notification(call: ToolCall, input: NotificationIdInput) -> Result<PinnedView, ToolError> {
    set_pinned(call, input, true).await
}

async fn unpin_notification(call: ToolCall, input: NotificationIdInput) -> Result<PinnedView, ToolError> {
    set_pinned(call, input, false).await
}

async fn set_pinned(
    call: ToolCall,
    input: NotificationIdInput,
    pinned: bool,
) -> Result<PinnedView, ToolError> {
    notifications::set_notification_pinned(call.ctx(), call.actor(), NotificationId::new(input.id), pinned)
        .await?;
    Ok(PinnedView { id: input.id, pinned })
}

/// Input of `watch_repository`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WatchRepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// `all`, `participating` (the default level) or `ignoring`.
    pub level: LevelArg,
}

async fn watch_repository(call: ToolCall, input: WatchRepositoryInput) -> Result<WatchView, ToolError> {
    let status = notifications::set_repository_watch(
        call.ctx(),
        call.actor(),
        RepoRef::from(input.repository),
        input.level.into(),
    )
    .await?;
    Ok(status.into())
}

/// Input of `get_watch_status`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetWatchStatusInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// An issue of the repository, to see whether you follow it.
    #[serde(default)]
    pub number: Option<i64>,
}

async fn get_watch_status(call: ToolCall, input: GetWatchStatusInput) -> Result<WatchView, ToolError> {
    let repo = RepoRef::from(input.repository);
    let status = notifications::get_repository_watch(call.ctx(), call.actor(), repo.clone()).await?;
    let mut view = WatchView::from(status);
    if let Some(number) = input.number {
        let subscription =
            notifications::get_issue_subscription(call.ctx(), call.actor(), IssueRef::new(repo, number))
                .await?;
        view.issue = Some(subscription.into());
    }
    Ok(view)
}

/// Input of `list_watched_repositories`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListWatchedInput {
    /// Only `all` or only `ignoring`; omit for both.
    #[serde(default)]
    pub level: Option<LevelArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most repositories on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

async fn list_watched_repositories(
    call: ToolCall,
    input: ListWatchedInput,
) -> Result<Listing<WatchedView>, ToolError> {
    let level = input.level.map(WatchLevel::from);
    call.page(
        input.cursor,
        input.limit,
        |page| notifications::list_watched_repositories(call.ctx(), call.actor(), level, page),
        WatchedView::from,
    )
    .await
}

/// Input of `subscribe_issue` and `unsubscribe_issue`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscribeInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
}

async fn subscribe_issue(call: ToolCall, input: SubscribeInput) -> Result<SubscriptionView, ToolError> {
    subscribe(call, input, true).await
}

async fn unsubscribe_issue(call: ToolCall, input: SubscribeInput) -> Result<SubscriptionView, ToolError> {
    subscribe(call, input, false).await
}

async fn subscribe(call: ToolCall, input: SubscribeInput, on: bool) -> Result<SubscriptionView, ToolError> {
    let subscription = notifications::set_issue_subscription(
        call.ctx(),
        call.actor(),
        IssueRef::new(RepoRef::from(input.repository), input.number),
        on,
    )
    .await?;
    Ok(subscription.into())
}
