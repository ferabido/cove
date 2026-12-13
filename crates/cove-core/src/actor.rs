//! Who acts.

use cove_store::ids::{TokenId, UserId};
use serde::Serialize;

/// Who caused something, as recorded in events (and later in the audit trail): the identity of an actor
/// without its permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActorRef {
    /// Nobody signed in.
    Anonymous,
    /// The server itself: jobs, hooks, local administration on the machine.
    System,
    /// A signed-in user.
    User {
        /// The user.
        user: UserId,
    },
    /// A user acting through an access token.
    Token {
        /// The user the token belongs to.
        user: UserId,
        /// The token.
        token: TokenId,
    },
}

impl ActorRef {
    /// The user behind the actor, if there is one.
    pub fn user(&self) -> Option<UserId> {
        match *self {
            Self::User { user } | Self::Token { user, .. } => Some(user),
            Self::Anonymous | Self::System => None,
        }
    }
}
