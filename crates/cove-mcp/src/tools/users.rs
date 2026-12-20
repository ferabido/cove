//! The `users` toolset: `list_users` and `get_user` (the sample tools of the framework, E03.3) and the
//! commands of E03.7: `create_user`, `update_user`, `disable_user`, `enable_user`. The token tools of the
//! toolset are in `tokens.rs`.
//!
//! **No passwords over MCP.** `create_user` and `update_user` take no password: a password would travel
//! through the model's context and the client's logs. Users get tokens (`create_token`); a password is set
//! with the `ferabido-cove` command line, or by the user in the web interface once it exists (M16).

use cove_core::idempotency;
use cove_core::users::{
    self, CreateUser, UpdateUser, User, UserPrivate, UserQuery, UserRef, UserState, UserSummary,
};
use cove_core::{Access, Scope, ScopeCategory, UserId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::check_confirm;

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

/// The scopes that let a token change users.
const ADMIN_WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];

/// `create_user`.
pub const CREATE_USER: ToolSpec = ToolSpec {
    name: "create_user",
    title: "Create a user",
    description: "Create a user account (administrators only). Sets no password: give the user a token with create_token; a password is set on the command line or in the web interface. Pass idempotency_key to make a retry safe. Returns the new profile.",
    toolset: "users",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: ADMIN_WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_user`.
pub const UPDATE_USER: ToolSpec = ToolSpec {
    name: "update_user",
    title: "Update a user",
    description: "Change a user's display name, e-mail address or administrator flag; fields you omit stay as they are. Users may change their own display name and e-mail; the administrator flag needs an administrator. Returns the profile.",
    toolset: "users",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: &[
        Scope::Category(Access::Write, ScopeCategory::User),
        Scope::Category(Access::Write, ScopeCategory::Admin),
    ],
    budget: Budget::DEFAULT,
};

/// `disable_user`.
pub const DISABLE_USER: ToolSpec = ToolSpec {
    name: "disable_user",
    title: "Disable a user",
    description: "Disable a user account (administrators only): the user can no longer sign in and their tokens stop working. Nothing is deleted; enable_user undoes it. The last administrator cannot be disabled. Give confirm with the user's name.",
    toolset: "users",
    effect: Effect::Destructive { idempotent: true },
    open_world: false,
    scopes: ADMIN_WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `enable_user`.
pub const ENABLE_USER: ToolSpec = ToolSpec {
    name: "enable_user",
    title: "Enable a user",
    description: "Enable a disabled user account again (administrators only). Returns the profile.",
    toolset: "users",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: ADMIN_WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `approve_user`.
pub const APPROVE_USER: ToolSpec = ToolSpec {
    name: "approve_user",
    title: "Approve a sign-up",
    description: "Approve a sign-up that waits for an administrator (registration policy \"approval\"): the account becomes active and can sign in. Approving an account that does not wait changes nothing (administrators only). Returns the profile.",
    toolset: "users",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: ADMIN_WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_preferences`.
pub const GET_PREFERENCES: ToolSpec = ToolSpec {
    name: "get_preferences",
    title: "Get display preferences",
    description: "Get your display preferences: the language of the web pages and e-mails (empty: follow the browser), the colour theme (system, light, dark) and the form of address in German (formal: Sie, informal: du; empty: the default of the instance). Administrators may name another user.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_preferences`.
pub const UPDATE_PREFERENCES: ToolSpec = ToolSpec {
    name: "update_preferences",
    title: "Change display preferences",
    description: "Change your display preferences: language (a tag such as en or de; empty follows the browser), theme (system, light, dark) and german_address (formal for Sie, informal for du; empty uses the default of the instance; only German texts are affected). Fields you omit stay as they are. Administrators may name another user. Returns all preferences.",
    toolset: "users",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: &[
        Scope::Category(Access::Write, ScopeCategory::User),
        Scope::Category(Access::Write, ScopeCategory::Admin),
    ],
    budget: Budget::DEFAULT,
};

/// Adds the tools of the toolset.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_USERS, list_users)
        .add(GET_USER, get_user)
        .add(CREATE_USER, create_user)
        .add(UPDATE_USER, update_user)
        .add(DISABLE_USER, disable_user)
        .add(ENABLE_USER, enable_user)
        .add(APPROVE_USER, approve_user)
        .add(GET_PREFERENCES, get_preferences)
        .add(UPDATE_PREFERENCES, update_preferences);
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

/// Input of `create_user`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateUserInput {
    /// The name: ASCII letters, digits, `-`, `_` and `.`, starting with a letter or digit, at most 40
    /// characters. Unique without regard to case.
    pub name: String,
    /// The e-mail address; unique.
    pub email: String,
    /// The display name; omit for none.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Make the user an administrator; default false.
    #[serde(default)]
    pub is_admin: bool,
    /// A string you choose (at most 64 characters). A repeat of this call with the same key within 24
    /// hours returns the first user instead of creating another.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Input of `update_user`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateUserInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// A new display name; an empty string removes it.
    #[serde(default)]
    pub display_name: Option<String>,
    /// A new e-mail address.
    #[serde(default)]
    pub email: Option<String>,
    /// Grant or revoke the administrator flag (administrators only).
    #[serde(default)]
    pub is_admin: Option<bool>,
}

/// Input of `disable_user`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DisableUserInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// The user's name, to confirm which account is disabled. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `enable_user`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnableUserInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
}

/// Input of `approve_user`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveUserInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
}

async fn create_user(call: ToolCall, input: CreateUserInput) -> Result<UserProfile, ToolError> {
    const TOOL: &str = "create_user";
    if let Some(key) = &input.idempotency_key
        && let Some(id) = idempotency::find(call.ctx(), call.actor(), TOOL, key).await?
    {
        // The first call's user, read again (it is never deleted).
        match users::get_user(call.ctx(), call.actor(), UserRef::Id(UserId::new(id))).await {
            Ok(user) => return Ok(UserProfile::from(user)),
            Err(cove_core::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let user = users::create_user(
        call.ctx(),
        call.actor(),
        CreateUser {
            name: input.name,
            email: input.email,
            display_name: input.display_name,
            is_admin: input.is_admin,
            password: None,
        },
    )
    .await?;
    if let Some(key) = &input.idempotency_key {
        idempotency::remember(call.ctx(), call.actor(), TOOL, key, user.id.get()).await?;
    }
    Ok(UserProfile::from(user))
}

async fn update_user(call: ToolCall, input: UpdateUserInput) -> Result<UserProfile, ToolError> {
    let mut change = UpdateUser::of(UserRef::from(input.user));
    change.display_name = input.display_name;
    change.email = input.email;
    change.is_admin = input.is_admin;
    let user = users::update_user(call.ctx(), call.actor(), change).await?;
    Ok(UserProfile::from(user))
}

async fn disable_user(call: ToolCall, input: DisableUserInput) -> Result<UserProfile, ToolError> {
    let target: UserRef = input.user.into();
    let user = users::get_user(call.ctx(), call.actor(), target.clone()).await?;
    check_confirm(&input.confirm, &user.name)?;
    let user = users::disable_user(call.ctx(), call.actor(), UserRef::Id(user.id)).await?;
    Ok(UserProfile::from(user))
}

async fn enable_user(call: ToolCall, input: EnableUserInput) -> Result<UserProfile, ToolError> {
    let user = users::enable_user(call.ctx(), call.actor(), input.user.into()).await?;
    Ok(UserProfile::from(user))
}

async fn approve_user(call: ToolCall, input: ApproveUserInput) -> Result<UserProfile, ToolError> {
    let user = users::approve_user(call.ctx(), call.actor(), input.user.into()).await?;
    Ok(UserProfile::from(user))
}

/// Input of `get_preferences`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetPreferencesInput {
    /// The user: the name or the numeric id; omit for yourself (others: administrators only).
    #[serde(default)]
    pub user: Option<UserArg>,
}

/// Input of `update_preferences`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePreferencesInput {
    /// The user: the name or the numeric id; omit for yourself (others: administrators only).
    #[serde(default)]
    pub user: Option<UserArg>,
    /// A language tag in lowercase letters (`en`, `de`); an empty string follows the browser.
    #[serde(default)]
    pub language: Option<String>,
    /// The colour theme.
    #[serde(default)]
    pub theme: Option<ThemeArg>,
    /// The form of address in German: `formal` (Sie) or `informal` (du); an empty string uses the default of
    /// the instance. Only German texts change.
    #[serde(default)]
    pub german_address: Option<String>,
}

/// The colour theme of the web pages.
// No doc comments on the variants: the schema stays a plain `enum` (see `TruncationReason`).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThemeArg {
    System,
    Light,
    Dark,
}

impl From<ThemeArg> for users::Theme {
    fn from(theme: ThemeArg) -> users::Theme {
        match theme {
            ThemeArg::System => users::Theme::System,
            ThemeArg::Light => users::Theme::Light,
            ThemeArg::Dark => users::Theme::Dark,
        }
    }
}

impl From<users::Theme> for ThemeArg {
    fn from(theme: users::Theme) -> ThemeArg {
        match theme {
            users::Theme::System => ThemeArg::System,
            users::Theme::Light => ThemeArg::Light,
            users::Theme::Dark => ThemeArg::Dark,
        }
    }
}

/// A user's display preferences.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PreferencesView {
    /// The language tag; empty: follow the browser.
    pub language: String,
    /// The colour theme.
    pub theme: ThemeArg,
    /// The form of address in German (`formal`, `informal`); empty: the default of the instance.
    pub german_address: String,
}

impl ToolOutput for PreferencesView {}

impl From<users::Preferences> for PreferencesView {
    fn from(preferences: users::Preferences) -> PreferencesView {
        PreferencesView {
            language: preferences.language.unwrap_or_default(),
            theme: preferences.theme.into(),
            german_address: preferences.german_address.unwrap_or_default(),
        }
    }
}

/// The user of a preferences call: the one named, else the caller.
fn preferences_user(call: &ToolCall, user: Option<UserArg>) -> Result<UserRef, ToolError> {
    match (user, call.actor().user_id()) {
        (Some(user), _) => Ok(user.into()),
        (None, Some(me)) => Ok(UserRef::Id(me)),
        (None, None) => Err(cove_core::Error::Unauthenticated.into()),
    }
}

async fn get_preferences(call: ToolCall, input: GetPreferencesInput) -> Result<PreferencesView, ToolError> {
    let user = preferences_user(&call, input.user)?;
    let preferences = users::get_preferences(call.ctx(), call.actor(), user).await?;
    Ok(preferences.into())
}

async fn update_preferences(
    call: ToolCall,
    input: UpdatePreferencesInput,
) -> Result<PreferencesView, ToolError> {
    let user = preferences_user(&call, input.user)?;
    let preferences = users::update_preferences(
        call.ctx(),
        call.actor(),
        users::UpdatePreferences {
            user,
            language: input.language,
            theme: input.theme.map(Into::into),
            german_address: input.german_address,
        },
    )
    .await?;
    Ok(preferences.into())
}
