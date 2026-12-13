//! The session tools of the `users` toolset (E04.10): `list_sessions`, `revoke_session`.
//!
//! Browser sessions of a user with their device and address; a session's value is never shown.

use cove_core::SessionId;
use cove_core::sessions::{self, Session};
use cove_core::users::UserRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::check_confirm;
use crate::tools::users::UserArg;
use cove_core::{Access, Scope, ScopeCategory};

const READ_SCOPES: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const WRITE_SCOPES: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];

/// `list_sessions`.
pub const LIST_SESSIONS: ToolSpec = ToolSpec {
    name: "list_sessions",
    title: "List browser sessions",
    description: "List the browser sessions signed in to your account (or another user's as an administrator), most recently used first, with device, address and last use. Never shows session values. Use revoke_session to end one.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `revoke_session`.
pub const REVOKE_SESSION: ToolSpec = ToolSpec {
    name: "revoke_session",
    title: "Revoke a browser session",
    description: "End a browser session by id: the browser is signed out at its next request. Give confirm with the session's id as text. Cannot be undone; the user signs in again.",
    toolset: "users",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_SESSIONS, list_sessions)
        .add(REVOKE_SESSION, revoke_session);
}

/// Input of `list_sessions`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListSessionsInput {
    /// Whose sessions: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of `revoke_session`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeSessionInput {
    /// The session's id, from list_sessions.
    pub session: i64,
    /// The session's id as text, to confirm which session ends. A wrong value changes nothing.
    pub confirm: String,
}

/// A browser session, without its value.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SessionView {
    /// The stable id.
    pub id: i64,
    /// The user's id.
    pub user_id: i64,
    /// Browser and system (derived from the user agent; client-provided, so user content); empty when
    /// unknown.
    pub device: Untrusted,
    /// The client address at sign-in; absent when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// When the user signed in (RFC 3339, UTC).
    pub created_at: String,
    /// When the session was last used, to the minute (RFC 3339, UTC).
    pub last_seen_at: String,
    /// When it ends at the latest (RFC 3339, UTC).
    pub expires_at: String,
}

impl From<Session> for SessionView {
    fn from(session: Session) -> SessionView {
        SessionView {
            id: session.id.get(),
            user_id: session.user.get(),
            device: Untrusted::new(session.device),
            address: session.address,
            created_at: session.created_at.to_string(),
            last_seen_at: session.last_seen_at.to_string(),
            expires_at: session.expires_at.to_string(),
        }
    }
}

/// The result of `list_sessions`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SessionList {
    /// The sessions, most recently used first (at most 50).
    pub sessions: Vec<SessionView>,
}

impl ToolOutput for SessionList {}

async fn list_sessions(call: ToolCall, input: ListSessionsInput) -> Result<SessionList, ToolError> {
    let listed = sessions::list_sessions(call.ctx(), call.actor(), input.user.map(UserRef::from)).await?;
    Ok(SessionList {
        sessions: listed.into_iter().map(SessionView::from).collect(),
    })
}

/// The result of `revoke_session`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SessionRevoked {
    /// The id of the ended session.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for SessionRevoked {}

async fn revoke_session(call: ToolCall, input: RevokeSessionInput) -> Result<SessionRevoked, ToolError> {
    let id = SessionId::new(input.session);
    // NotFound for a session that is not the actor's, before the confirmation says anything.
    sessions::get_session(call.ctx(), call.actor(), id).await?;
    check_confirm(&input.confirm, &id.get().to_string())?;
    sessions::revoke_session(call.ctx(), call.actor(), id).await?;
    Ok(SessionRevoked {
        id: id.get(),
        message: "The session is ended; its browser is signed out at the next request.".to_owned(),
    })
}
