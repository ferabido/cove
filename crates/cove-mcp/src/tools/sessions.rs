//! The session tools of the `users` toolset (E04.10): `list_sessions`, `revoke_session`; and
//! `delete_account` (E04.11).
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
        .add(REVOKE_SESSION, revoke_session)
        .add(DELETE_ACCOUNT, delete_account);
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

// ---------------------------------------------------------------------------------------------------
// Account deletion (E04.11)

/// `delete_account`.
pub const DELETE_ACCOUNT: ToolSpec = ToolSpec {
    name: "delete_account",
    title: "Delete an account",
    description: "Delete your own account (or another user's as an administrator). The account is disabled at once and deleted after a grace period (7 days by default) unless the user signs in again; what the user wrote in issues and comments stays under the name ghost. Blocked while the user owns repositories or is the only owner of an organization: the result then lists them (status blocked) and nothing changes. Give confirm with the account's name.",
    toolset: "users",
    effect: Effect::Destructive { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Input of `delete_account`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteAccountInput {
    /// The account's name, to confirm which account is deleted. A wrong name changes nothing.
    pub confirm: String,
    /// Whose account: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// A repository or organization that blocks a deletion.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BlockerView {
    /// The id.
    pub id: i64,
    /// The name (user content).
    pub name: Untrusted,
}

/// The result of `delete_account`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AccountDeletionView {
    /// `scheduled` (the account is disabled and will be deleted) or `blocked` (nothing changed).
    pub status: &'static str,
    /// From when the account is deleted (RFC 3339, UTC); only when scheduled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_at: Option<String>,
    /// Repositories the user owns and has to transfer or delete first; only when blocked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<BlockerView>,
    /// Organizations the user alone owns and has to hand over first; only when blocked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub organizations: Vec<BlockerView>,
    /// What happened and how to go on.
    pub message: String,
}

impl ToolOutput for AccountDeletionView {}

async fn delete_account(call: ToolCall, input: DeleteAccountInput) -> Result<AccountDeletionView, ToolError> {
    use cove_core::users::{RequestAccountDeletion, account_deletion_blockers, request_account_deletion};
    let user = match input.user {
        Some(user) => UserRef::from(user),
        None => UserRef::Id(
            call.actor()
                .user_id()
                .ok_or_else(|| ToolError::invalid("user", cove_core::codes::REQUIRED))?,
        ),
    };
    let blockers = account_deletion_blockers(call.ctx(), call.actor(), user.clone()).await?;
    if !blockers.is_empty() {
        return Ok(AccountDeletionView {
            status: "blocked",
            due_at: None,
            repositories: blockers
                .repositories
                .into_iter()
                .map(|r| BlockerView { id: r.id.get(), name: Untrusted::new(r.name) })
                .collect(),
            organizations: blockers
                .organizations
                .into_iter()
                .map(|o| BlockerView { id: o.id.get(), name: Untrusted::new(o.name) })
                .collect(),
            message: "The account cannot be deleted yet: transfer or delete the repositories and hand over the organizations listed, then call again.".to_owned(),
        });
    }
    let scheduled = request_account_deletion(
        call.ctx(),
        call.actor(),
        RequestAccountDeletion::new(user, input.confirm),
    )
    .await?;
    Ok(AccountDeletionView {
        status: "scheduled",
        due_at: Some(scheduled.due_at.to_string()),
        repositories: Vec::new(),
        organizations: Vec::new(),
        message: "The account is disabled and its sessions ended. It is deleted from the due time on unless the user signs in again or an administrator cancels.".to_owned(),
    })
}
