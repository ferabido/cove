//! Watching, subscriptions and the notification inbox (E13.1, E13.2). Developer documentation:
//! `docs/dev/notifications.md`.
//!
//! - [`rules`]: the pure function that decides who is notified by which event ([`rules::decide`]).
//! - `watch.rs`: [`set_repository_watch`], [`get_repository_watch`], [`list_watched_repositories`],
//!   [`set_issue_subscription`], [`get_issue_subscription`].
//!
//! Everything here is about the signed-in user themself: a token needs `read:notification` to read and
//! `write:notification` to change (`all` has both); `System` and anonymous actors have no inbox.

pub mod rules;
mod watch;

use serde::{Deserialize, Serialize};

pub use rules::{Cause, Interest, Reason, Recipient};
pub use watch::{
    IssueSubscription, SubscriptionState, WatchStatus, WatchedRepository, get_issue_subscription,
    get_repository_watch, list_watched_repositories, set_issue_subscription, set_repository_watch,
};

use cove_store::ids::UserId;

use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::error::Error;

/// How a user follows a repository. In JSON `all`, `participating`, `ignoring`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchLevel {
    /// Every new issue and every comment, close and reopen of the repository.
    All,
    /// Only what the user takes part in: threads they follow (as author, commenter, mentioned, assigned or
    /// by choice) and what addresses them. The default.
    #[default]
    Participating,
    /// Nothing at all, not even mentions and assignments.
    Ignoring,
}

impl WatchLevel {
    /// The JSON form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Participating => "participating",
            Self::Ignoring => "ignoring",
        }
    }

    /// The level named `text`; `None` for any other.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::All, Self::Participating, Self::Ignoring]
            .into_iter()
            .find(|level| level.as_str() == text)
    }

    /// The stored form: the default has no row.
    pub(crate) fn stored(self) -> Option<&'static str> {
        match self {
            Self::All => Some("all"),
            Self::Ignoring => Some("ignoring"),
            Self::Participating => None,
        }
    }

    pub(crate) fn from_stored(text: Option<&str>) -> Result<Self, Error> {
        match text {
            None => Ok(Self::Participating),
            Some("all") => Ok(Self::All),
            Some("ignoring") => Ok(Self::Ignoring),
            Some(other) => {
                tracing::error!(level = other, "unknown watch level in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// The signed-in user behind `actor` for a call that needs the notification scope `access`.
///
/// Errors: `Unauthenticated` (anonymous), `Forbidden` (a token without the scope, `System`, a deploy key).
pub(crate) fn member(actor: &Actor, access: Access) -> Result<UserId, Error> {
    actor.require_scope(Scope::Category(access, ScopeCategory::Notification))?;
    actor.user_id().ok_or(Error::Forbidden)
}
