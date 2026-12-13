//! The `users` toolset: `list_users` and `get_user` (the sample tools of the framework, E03.3); E03.7
//! adds the commands.

use cove_core::users::{self, User, UserPrivate, UserQuery, UserRef, UserState, UserSummary};
use cove_core::{Access, Scope, ScopeCategory, UserId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};

/// The scopes that let a token see the users tools.
const READ_SCOPES: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];

/// `list_users`.
pub const LIST_USERS: ToolSpec = ToolSpec {
    name: "list_users",
    title: "List users",
    description: "List the users of the instance, ordered by name, one page at a time. Filter by the start of the name with name_prefix. Private fields (e-mail, administrator, state) are shown only for yourself and to administrators. Use get_user for one user you know by name.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_user`.
pub const GET_USER: ToolSpec = ToolSpec {
    name: "get_user",
    title: "Get a user",
    description: "Get one user's profile by name or numeric id. Private fields (e-mail, administrator, state) are shown only for yourself and to administrators.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools of the toolset.
pub fn register(registry: &mut Registry) {
    registry.add(LIST_USERS, list_users).add(GET_USER, get_user);
}

/// Input of `list_users`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListUsersInput {
    /// Only users whose name starts with this text (case does not matter).
    #[serde(default)]
    pub name_prefix: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most users on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_user`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetUserInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
}

/// A user given by name or by id.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum UserArg {
    /// The numeric id.
    Id(i64),
    /// The name.
    Name(String),
}

impl From<UserArg> for UserRef {
    fn from(user: UserArg) -> UserRef {
        match user {
            UserArg::Id(id) => UserRef::Id(UserId::new(id)),
            UserArg::Name(name) => UserRef::Name(name),
        }
    }
}

/// A user in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UserItem {
    /// The stable id.
    pub id: i64,
    /// The name (letters, digits, `-`, `_`, `.`); case-insensitively unique.
    pub name: String,
    /// The display name the user chose (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// Present only for yourself and to administrators.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private: Option<PrivateFields>,
}

/// One user's profile.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UserProfile {
    /// The stable id.
    pub id: i64,
    /// The name (letters, digits, `-`, `_`, `.`); case-insensitively unique.
    pub name: String,
    /// The display name the user chose (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// When the account was created (RFC 3339, UTC).
    pub created_at: String,
    /// Present only for yourself and to administrators.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private: Option<PrivateFields>,
}

impl ToolOutput for UserProfile {}

/// The fields of an account only the user and administrators see.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PrivateFields {
    /// The e-mail address.
    pub email: String,
    /// Administrator of the instance.
    pub is_admin: bool,
    /// `active`, or `disabled` (cannot sign in; tokens stop working).
    pub state: AccountState,
    /// When the account was last changed (RFC 3339, UTC).
    pub updated_at: String,
}

/// The state of an account.
// No doc comments on the variants: the schema stays a plain `enum` (see `TruncationReason`).
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccountState {
    Active,
    Disabled,
}

impl From<&UserPrivate> for PrivateFields {
    fn from(private: &UserPrivate) -> PrivateFields {
        PrivateFields {
            email: private.email.clone(),
            is_admin: private.is_admin,
            state: match private.state {
                UserState::Active => AccountState::Active,
                UserState::Disabled => AccountState::Disabled,
            },
            updated_at: private.updated_at.to_string(),
        }
    }
}

impl From<UserSummary> for UserItem {
    fn from(user: UserSummary) -> UserItem {
        UserItem {
            id: user.id.get(),
            display_name: Untrusted::non_empty(&user.display_name),
            private: user.private.as_ref().map(PrivateFields::from),
            name: user.name,
        }
    }
}

impl From<User> for UserProfile {
    fn from(user: User) -> UserProfile {
        UserProfile {
            id: user.id.get(),
            display_name: Untrusted::non_empty(&user.display_name),
            created_at: user.created_at.to_string(),
            private: user.private.as_ref().map(PrivateFields::from),
            name: user.name,
        }
    }
}

async fn list_users(call: ToolCall, input: ListUsersInput) -> Result<Listing<UserItem>, ToolError> {
    let query = UserQuery {
        name_prefix: input.name_prefix,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| users::list_users(call.ctx(), call.actor(), query.clone(), page),
        UserItem::from,
    )
    .await
}

async fn get_user(call: ToolCall, input: GetUserInput) -> Result<UserProfile, ToolError> {
    let user = users::get_user(call.ctx(), call.actor(), input.user.into()).await?;
    Ok(UserProfile::from(user))
}
