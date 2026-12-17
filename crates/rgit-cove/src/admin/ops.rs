//! The admin operations: a closed set of requests, their results and errors, and [`execute`], which runs
//! one of them through the services of `cove-core`.
//!
//! The same types travel over the control socket ([`crate::control`]) and are run in-process by the
//! command line on a stopped instance, so both modes behave the same. Every operation acts as
//! [`Actor::System`]: whoever can open the data directory or its control socket on this machine is
//! trusted with the instance, like `gitea admin` (docs/concept/08-security.md, "Local administration").
//!
//! This is an interface: it translates operations into service calls and service results into these
//! types. It holds no rules; the services decide.

use std::fmt;

use cove_core::auth_sources::{self, CreateAuthSource, SourceConfig, SourceKind, UpdateAuthSource};
use cove_core::tokens::{self, CreateToken, CreatedToken, TokenInfo, TokenQuery};
use cove_core::users::{
    self, CreateUser, Password, SetPassword, UpdateUser, User, UserQuery, UserRef, UserState, UserSummary,
};
use cove_core::{Actor, Ctx, Cursor, Error, PageRequest, RepoId, Scopes, Timestamp, TokenId, UserId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A secret on the wire (a password): never shown by `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    /// Wraps a secret.
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// The secret, to show it to the person who asked for it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    fn into_password(self) -> Password {
        Password::new(self.0)
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// One admin operation. In JSON the operation's name is the field `op`, its arguments are the other
/// fields: `{"op":"user_disable","user":"alice"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AdminOp {
    /// Create a user. Without a password the user cannot sign in with one until it is set.
    UserCreate {
        /// The name.
        name: String,
        /// The e-mail address.
        email: String,
        /// The display name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_name: Option<String>,
        /// Make the user an administrator.
        #[serde(default)]
        admin: bool,
        /// The password.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<Secret>,
    },
    /// One page of users, ordered by name.
    UserList {
        /// Only names starting with this text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
        /// The `next_cursor` of the previous page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        /// The page size (the service's default and maximum apply).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// Set a user's password without the current one.
    UserResetPassword {
        /// The user's name.
        user: String,
        /// The new password.
        password: Secret,
    },
    /// Grant or revoke the administrator flag.
    UserSetAdmin {
        /// The user's name.
        user: String,
        /// Administrator from now on, or not.
        admin: bool,
    },
    /// Disable a user's account.
    UserDisable {
        /// The user's name.
        user: String,
    },
    /// Enable a disabled account again.
    UserEnable {
        /// The user's name.
        user: String,
    },
    /// Create an access token for a user; its value is returned once.
    TokenCreate {
        /// The owner's name.
        user: String,
        /// The token's name.
        name: String,
        /// The scopes, in Gitea's comma-separated text form.
        scopes: Scopes,
        /// The token stops working at this time.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<Timestamp>,
        /// The token may only read.
        #[serde(default)]
        read_only: bool,
    },
    /// One page of a user's tokens, oldest first (no values).
    TokenList {
        /// The owner's name.
        user: String,
        /// The `next_cursor` of the previous page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        /// The page size (the service's default and maximum apply).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    /// Revoke an access token.
    TokenRevoke {
        /// The token's id.
        id: TokenId,
    },
    /// Queue a test e-mail (E13.3).
    MailTest {
        /// The address to send it to.
        to: String,
    },
    /// List the authentication sources (E04.15).
    AuthList,
    /// One authentication source.
    AuthShow {
        /// Its id.
        id: i64,
    },
    /// Add an authentication source.
    AuthAdd {
        /// The kind (`oidc`).
        kind: String,
        /// The name.
        name: String,
        /// Enabled at once.
        enabled: bool,
        /// The kind's settings (without the secret).
        settings: Map<String, Value>,
        /// The secret (client secret), kept out of `settings` so it is never shown.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret: Option<Secret>,
    },
    /// Change an authentication source.
    AuthSet {
        /// Its id.
        id: i64,
        /// A new name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Enable or disable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        enabled: Option<bool>,
        /// The settings to change.
        settings: Map<String, Value>,
        /// A new secret.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret: Option<Secret>,
    },
    /// Delete an authentication source.
    AuthRemove {
        /// Its id.
        id: i64,
    },
    /// Test the connection of an authentication source.
    AuthTest {
        /// Its id.
        id: i64,
    },
    /// Synchronise an LDAP source now.
    AuthSync {
        /// Its id.
        id: i64,
    },
    /// Put the sources in this order.
    AuthOrder {
        /// The ids, first first.
        ids: Vec<i64>,
    },
    /// Switch local passwords off (site administrators keep theirs) or on.
    AuthLocalPasswords {
        /// Off when true.
        disabled: bool,
    },
    /// Write a backup of the instance to this file (an absolute path on the machine of the instance).
    Backup {
        /// The archive to write; it must not exist.
        file: String,
    },
    /// Check the instance and, with `repair`, repair what is safe to repair.
    Doctor {
        /// Repair simple findings.
        #[serde(default)]
        repair: bool,
    },
    /// Run maintenance on one repository (`owner/name`) or, without one, on all.
    Maintain {
        /// `gc`, `commit_graph` or `sizes`.
        task: String,
        /// `owner/name`; all repositories when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repository: Option<String>,
    },
    /// Verify the objects of a repository (`owner/name`).
    CheckRepository {
        /// `owner/name`.
        repository: String,
    },
    /// Import a Gitea instance from its data directory (E18.9).
    GiteaImport {
        /// An absolute directory on the server.
        data_dir: String,
        /// The database file, when not `<data_dir>/gitea.db`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        database: Option<String>,
        /// Check and report only.
        #[serde(default)]
        dry_run: bool,
    },
    /// Adopt existing bare repositories from the server's disk (E18.4).
    RepoAdopt {
        /// An absolute directory on the server.
        source: String,
        /// Read `source` as a tree of `<owner>/<name>.git`.
        #[serde(default)]
        tree: bool,
        /// The owner (user or organization name).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        /// The name of a single repository.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// `move`, `copy` or `hardlink`.
        mode: String,
        /// `public`, `internal` or `private`.
        visibility: String,
    },
}

impl AdminOp {
    /// The operation's name, as in JSON (`user_create`); safe to log.
    pub fn name(&self) -> &'static str {
        match self {
            Self::UserCreate { .. } => "user_create",
            Self::UserList { .. } => "user_list",
            Self::UserResetPassword { .. } => "user_reset_password",
            Self::UserSetAdmin { .. } => "user_set_admin",
            Self::UserDisable { .. } => "user_disable",
            Self::UserEnable { .. } => "user_enable",
            Self::TokenCreate { .. } => "token_create",
            Self::TokenList { .. } => "token_list",
            Self::TokenRevoke { .. } => "token_revoke",
            Self::MailTest { .. } => "mail_test",
            Self::AuthList => "auth_list",
            Self::AuthShow { .. } => "auth_show",
            Self::AuthAdd { .. } => "auth_add",
            Self::AuthSet { .. } => "auth_set",
            Self::AuthRemove { .. } => "auth_remove",
            Self::AuthTest { .. } => "auth_test",
            Self::AuthSync { .. } => "auth_sync",
            Self::AuthOrder { .. } => "auth_order",
            Self::AuthLocalPasswords { .. } => "auth_local_passwords",
            Self::Backup { .. } => "backup",
            Self::Doctor { .. } => "doctor",
            Self::Maintain { .. } => "maintain",
            Self::CheckRepository { .. } => "check_repository",
            Self::RepoAdopt { .. } => "repo_adopt",
            Self::GiteaImport { .. } => "gitea_import",
        }
    }
}

/// The result of an operation. In JSON the field `kind` names the variant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AdminOutput {
    /// A created user (create).
    UserCreated(CreatedUserInfo),
    /// One user (set-admin, disable, enable).
    User(UserInfo),
    /// A page of users (list).
    Users(UserPage),
    /// The password was set (reset-password).
    PasswordSet {
        /// The user's name as given.
        user: String,
    },
    /// A token was created (token create).
    TokenCreated(CreatedTokenInfo),
    /// A page of tokens (token list).
    Tokens(TokenPage),
    /// The token was revoked (token revoke).
    TokenRevoked {
        /// Its id.
        id: TokenId,
    },
    /// The test e-mail is queued (mail test).
    MailQueued {
        /// The address it goes to.
        to: String,
    },
    /// Authentication sources (auth list, order).
    AuthSources {
        /// The sources, in order.
        sources: Vec<AuthSourceInfo>,
    },
    /// One authentication source (auth show, add, set).
    AuthSource {
        /// The source.
        source: AuthSourceInfo,
    },
    /// The result of a connection test (auth test).
    AuthTested {
        /// The source.
        id: i64,
        /// Whether it works.
        ok: bool,
        /// What the test found.
        message: String,
    },
    /// The result of a synchronisation (auth sync).
    AuthSynced {
        /// The source.
        id: i64,
        /// Whether it worked.
        ok: bool,
        /// What it did.
        message: String,
    },
    /// A source was deleted (auth remove).
    AuthRemoved {
        /// Its id.
        id: i64,
    },
    /// The local password setting (auth local-passwords).
    LocalPasswords {
        /// Whether local passwords are off.
        disabled: bool,
    },
    /// The result of an operation of the instance (backup, doctor, maintenance): text for people and
    /// the same as data for scripts.
    Report {
        /// The text.
        text: String,
        /// The data.
        data: Value,
        /// Whether something needs attention (the command ends with a failure exit code).
        #[serde(default)]
        problems: bool,
    },
}

/// An authentication source as the admin operations return it (no secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSourceInfo {
    /// The id.
    pub id: i64,
    /// The kind.
    pub kind: String,
    /// The name.
    pub name: String,
    /// Whether it is enabled.
    pub enabled: bool,
    /// The place in the order.
    pub position: i64,
    /// The settings without secrets.
    pub config: Value,
    /// The address the provider redirects back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    /// How many accounts are linked.
    pub linked_accounts: i64,
    /// The last connection test: whether it worked and what it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_test: Option<(bool, String)>,
    /// The last synchronisation (LDAP): whether it worked and what it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<(bool, String)>,
}

impl From<cove_core::auth_sources::AuthSource> for AuthSourceInfo {
    fn from(source: cove_core::auth_sources::AuthSource) -> Self {
        Self {
            id: source.id,
            kind: source.kind.as_str().to_owned(),
            name: source.name,
            enabled: source.enabled,
            position: source.position,
            config: source.config,
            callback_url: source.callback_url,
            linked_accounts: source.linked_accounts,
            last_test: source.last_test.map(|t| (t.ok, t.message)),
            last_sync: source.last_sync.map(|t| (t.ok, t.message)),
        }
    }
}

/// A user account as the admin operations return it. The private fields are always present for local
/// administration; they are optional only because the services decide what an actor sees.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInfo {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// The e-mail address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Administrator of the instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_admin: Option<bool>,
    /// Active or disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<UserState>,
    /// When the account was created (absent in lists).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
    /// When the account was last changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Timestamp>,
}

impl From<User> for UserInfo {
    fn from(user: User) -> Self {
        let private = user.private;
        Self {
            id: user.id,
            name: user.name,
            display_name: user.display_name,
            email: private.as_ref().map(|p| p.email.clone()),
            is_admin: private.as_ref().map(|p| p.is_admin),
            state: private.as_ref().map(|p| p.state),
            created_at: Some(user.created_at),
            updated_at: private.as_ref().map(|p| p.updated_at),
        }
    }
}

impl From<UserSummary> for UserInfo {
    fn from(user: UserSummary) -> Self {
        let private = user.private;
        Self {
            id: user.id,
            name: user.name,
            display_name: user.display_name,
            email: private.as_ref().map(|p| p.email.clone()),
            is_admin: private.as_ref().map(|p| p.is_admin),
            state: private.as_ref().map(|p| p.state),
            created_at: None,
            updated_at: private.as_ref().map(|p| p.updated_at),
        }
    }
}

/// A created user and, for the first administrator of an instance, the bootstrap token with its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedUserInfo {
    /// The user.
    pub user: UserInfo,
    /// The bootstrap token, shown once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<CreatedTokenInfo>,
}

/// One page of users.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserPage {
    /// The users, ordered by name.
    pub users: Vec<UserInfo>,
    /// The cursor of the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// An access token as the admin operations return it: everything but its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenView {
    /// The id.
    pub id: TokenId,
    /// The owner's id.
    pub user: UserId,
    /// The name.
    pub name: String,
    /// The start of the value, to recognize the token.
    pub prefix: String,
    /// The scopes.
    pub scopes: Scopes,
    /// Whether the token may only read.
    pub read_only: bool,
    /// The repositories the token is restricted to; absent when it is not restricted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<RepoId>>,
    /// When it expires; absent when never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was last used, to the minute; absent when never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<Timestamp>,
}

impl From<TokenInfo> for TokenView {
    fn from(token: TokenInfo) -> Self {
        Self {
            id: token.id,
            user: token.user,
            name: token.name,
            prefix: token.prefix,
            scopes: token.scopes,
            read_only: token.read_only,
            repositories: token.repositories,
            expires_at: token.expires_at,
            created_at: token.created_at,
            last_used_at: token.last_used_at,
        }
    }
}

/// A created token with its value, which is never available again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedTokenInfo {
    /// The token.
    pub token: TokenView,
    /// Its value.
    pub secret: Secret,
}

impl From<CreatedToken> for CreatedTokenInfo {
    fn from(created: CreatedToken) -> Self {
        Self {
            token: created.token.into(),
            secret: Secret::new(created.secret.expose()),
        }
    }
}

/// One page of tokens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenPage {
    /// The tokens, oldest first.
    pub tokens: Vec<TokenView>,
    /// The cursor of the next page; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// An error as the admin operations return it: the service's error code and its data, or an error of the
/// control protocol. The command line turns it into an English message; it carries no text of its own
/// except `message` for protocol errors.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// The service's [`Error::code`] (`not_found`, `conflict`, `invalid`, ...) or a protocol code
    /// ([`BAD_REQUEST`], [`UNSUPPORTED_VERSION`], [`FORBIDDEN`]).
    pub code: String,
    /// The code of a conflict (`name_taken`, `last_admin`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    /// The invalid fields.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldErrorBody>,
    /// Seconds to wait before trying again (rate limited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    /// What the server could not understand (protocol errors only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The request could not be read: not JSON, an unknown operation, a missing argument, too long.
pub const BAD_REQUEST: &str = "bad_request";
/// The request's protocol version is not the server's.
pub const UNSUPPORTED_VERSION: &str = "unsupported_version";
/// The connecting process runs as another operating system user (also the service code `forbidden`).
pub const FORBIDDEN: &str = "forbidden";

impl ErrorBody {
    /// A protocol error with a message.
    pub fn protocol(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            conflict: None,
            fields: Vec::new(),
            retry_after_secs: None,
            message: Some(message.into()),
        }
    }
}

/// One invalid field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldErrorBody {
    /// The field as the service names it (`name`, `email`, `new`, `cursor`).
    pub field: String,
    /// What is wrong with it (`required`, `too_long`, ...).
    pub code: String,
}

impl From<Error> for ErrorBody {
    fn from(error: Error) -> Self {
        let mut body = Self {
            code: error.code().to_owned(),
            conflict: None,
            fields: Vec::new(),
            retry_after_secs: None,
            message: None,
        };
        match error {
            Error::Conflict { code } => body.conflict = Some(code.to_owned()),
            Error::Invalid { fields } => {
                body.fields = fields
                    .into_iter()
                    .map(|f| FieldErrorBody {
                        field: f.field.into_owned(),
                        code: f.code.to_owned(),
                    })
                    .collect();
            }
            Error::RateLimited { retry_after } => body.retry_after_secs = Some(retry_after.as_secs().max(1)),
            _ => {}
        }
        body
    }
}

/// `owner/name` as a repository reference.
fn repo_ref(text: &str) -> Result<cove_core::repos::RepoRef, ErrorBody> {
    match text.split_once('/') {
        Some((owner, name)) if !owner.is_empty() && !name.is_empty() => Ok(cove_core::repos::RepoRef::Name {
            owner: owner.to_owned(),
            name: name.to_owned(),
        }),
        _ => Err(Error::invalid("repository", cove_core::codes::INVALID).into()),
    }
}

/// Runs one operation through the services as [`Actor::System`].
// Service inputs are built with `..Default::default()` even when every field is set, so a new optional
// field does not break this (docs/dev/services.md).
#[allow(clippy::needless_update)]
pub async fn execute(ctx: &Ctx, op: AdminOp) -> Result<AdminOutput, ErrorBody> {
    let system = &Actor::System;
    let output = match op {
        AdminOp::UserCreate {
            name,
            email,
            display_name,
            admin,
            password,
        } => {
            let input = CreateUser {
                name,
                email,
                display_name,
                is_admin: admin,
                password: password.map(Secret::into_password),
                ..CreateUser::default()
            };
            if admin {
                // The first administrator also gets the bootstrap token (E04.3).
                let created = users::create_admin(ctx, system, input).await?;
                AdminOutput::UserCreated(CreatedUserInfo {
                    user: created.user.into(),
                    token: created.token.map(CreatedTokenInfo::from),
                })
            } else {
                AdminOutput::UserCreated(CreatedUserInfo {
                    user: users::create_user(ctx, system, input).await?.into(),
                    token: None,
                })
            }
        }
        AdminOp::UserList {
            prefix,
            cursor,
            limit,
        } => {
            let query = UserQuery {
                name_prefix: prefix,
                ..UserQuery::default()
            };
            let page = PageRequest {
                cursor: cursor.map(Cursor::from),
                limit,
            };
            let page = users::list_users(ctx, system, query, page).await?;
            AdminOutput::Users(UserPage {
                users: page.items.into_iter().map(UserInfo::from).collect(),
                next_cursor: page.next_cursor.map(|c| c.to_string()),
            })
        }
        AdminOp::UserResetPassword { user, password } => {
            let input = SetPassword {
                user: UserRef::Name(user.clone()),
                current: None,
                new: password.into_password(),
            };
            users::set_password(ctx, system, input).await?;
            AdminOutput::PasswordSet { user }
        }
        AdminOp::UserSetAdmin { user, admin } => {
            let input = UpdateUser {
                is_admin: Some(admin),
                ..UpdateUser::of(user)
            };
            AdminOutput::User(users::update_user(ctx, system, input).await?.into())
        }
        AdminOp::UserDisable { user } => AdminOutput::User(
            users::disable_user(ctx, system, UserRef::Name(user))
                .await?
                .into(),
        ),
        AdminOp::UserEnable { user } => {
            AdminOutput::User(users::enable_user(ctx, system, UserRef::Name(user)).await?.into())
        }
        AdminOp::TokenCreate {
            user,
            name,
            scopes,
            expires_at,
            read_only,
        } => {
            let input = CreateToken {
                user: Some(UserRef::Name(user)),
                name,
                scopes,
                expires_at,
                read_only,
                ..CreateToken::default()
            };
            let created = tokens::create_token(ctx, system, input).await?;
            AdminOutput::TokenCreated(created.into())
        }
        AdminOp::TokenList { user, cursor, limit } => {
            let query = TokenQuery {
                user: Some(UserRef::Name(user)),
                ..TokenQuery::default()
            };
            let page = PageRequest {
                cursor: cursor.map(Cursor::from),
                limit,
            };
            let page = tokens::list_tokens(ctx, system, query, page).await?;
            AdminOutput::Tokens(TokenPage {
                tokens: page.items.into_iter().map(TokenView::from).collect(),
                next_cursor: page.next_cursor.map(|c| c.to_string()),
            })
        }
        AdminOp::TokenRevoke { id } => {
            tokens::revoke_token(ctx, system, id).await?;
            AdminOutput::TokenRevoked { id }
        }
        AdminOp::MailTest { to } => {
            cove_core::mail::send_test_mail(ctx, system, &to).await?;
            AdminOutput::MailQueued {
                to: to.trim().to_owned(),
            }
        }
        AdminOp::AuthList => AdminOutput::AuthSources {
            sources: auth_sources::list_auth_sources(ctx, system)
                .await?
                .into_iter()
                .map(AuthSourceInfo::from)
                .collect(),
        },
        AdminOp::AuthShow { id } => AdminOutput::AuthSource {
            source: auth_sources::get_auth_source(ctx, system, id).await?.into(),
        },
        AdminOp::AuthAdd {
            kind,
            name,
            enabled,
            mut settings,
            secret,
        } => {
            let kind =
                SourceKind::parse(&kind).ok_or_else(|| Error::invalid("kind", cove_core::codes::INVALID))?;
            if let (Some(secret), Some(field)) = (secret, kind.secret_fields().first()) {
                settings.insert((*field).to_owned(), Value::String(secret.expose().to_owned()));
            }
            let config = SourceConfig::from_settings(kind, settings)?;
            let created = auth_sources::create_auth_source(
                ctx,
                system,
                CreateAuthSource {
                    name,
                    config,
                    enabled,
                },
            )
            .await?;
            AdminOutput::AuthSource {
                source: created.into(),
            }
        }
        AdminOp::AuthSet {
            id,
            name,
            enabled,
            mut settings,
            secret,
        } => {
            if let Some(secret) = secret {
                let kind = auth_sources::get_auth_source(ctx, system, id).await?.kind;
                if let Some(field) = kind.secret_fields().first() {
                    settings.insert((*field).to_owned(), Value::String(secret.expose().to_owned()));
                }
            }
            let settings = (!settings.is_empty()).then_some(settings);
            let changed = auth_sources::update_auth_source(
                ctx,
                system,
                UpdateAuthSource {
                    id,
                    name,
                    enabled,
                    settings,
                },
            )
            .await?;
            AdminOutput::AuthSource {
                source: changed.into(),
            }
        }
        AdminOp::AuthRemove { id } => {
            auth_sources::delete_auth_source(ctx, system, id).await?;
            AdminOutput::AuthRemoved { id }
        }
        AdminOp::AuthTest { id } => {
            let outcome = auth_sources::test_auth_source(ctx, system, id).await?;
            AdminOutput::AuthTested {
                id,
                ok: outcome.ok,
                message: outcome.message,
            }
        }
        AdminOp::AuthSync { id } => {
            let outcome = auth_sources::sync_auth_source(ctx, system, id).await?;
            AdminOutput::AuthSynced {
                id,
                ok: outcome.ok,
                message: outcome.message,
            }
        }
        AdminOp::AuthOrder { ids } => AdminOutput::AuthSources {
            sources: auth_sources::reorder_auth_sources(ctx, system, ids)
                .await?
                .into_iter()
                .map(AuthSourceInfo::from)
                .collect(),
        },
        AdminOp::Backup { file } => {
            let outcome = cove_core::backup::create_backup(
                ctx,
                system,
                cove_core::backup::BackupTarget::File(file.into()),
            )
            .await?;
            AdminOutput::Report {
                text: format!(
                    "backup written to {}\n  {} bytes, {} repositories, {} files{}\n",
                    outcome.path.display(),
                    outcome.bytes,
                    outcome.repositories,
                    outcome.files,
                    if outcome.skipped > 0 {
                        format!(", {} vanished while read and were skipped", outcome.skipped)
                    } else {
                        String::new()
                    }
                ),
                data: serde_json::json!({
                    "path": outcome.path.display().to_string(),
                    "bytes": outcome.bytes,
                    "repositories": outcome.repositories,
                    "files": outcome.files,
                    "skipped": outcome.skipped,
                    "schema_version": outcome.schema_version,
                }),
                problems: false,
            }
        }
        AdminOp::Doctor { repair } => {
            let report = cove_core::doctor::run_doctor(ctx, system, repair).await?;
            let mut text = String::new();
            for finding in &report.findings {
                text.push_str(&format!(
                    "{:<7} {}  {}{}\n",
                    finding.severity.as_str(),
                    finding.code,
                    finding.message,
                    if finding.repaired { "  [repaired]" } else { "" }
                ));
            }
            text.push_str(&format!(
                "{} repositories checked, {}\n",
                report.repositories_checked,
                if report.has_problems() {
                    "problems remain"
                } else {
                    "no problems"
                }
            ));
            AdminOutput::Report {
                problems: report.has_problems(),
                data: serde_json::to_value(&report).unwrap_or_default(),
                text,
            }
        }
        AdminOp::Maintain { task, repository } => {
            let Some(task) = cove_core::maintenance::Task::parse(&task) else {
                return Err(Error::invalid("task", cove_core::codes::UNKNOWN).into());
            };
            match repository {
                Some(name) => {
                    let outcome =
                        cove_core::maintenance::maintain_repository(ctx, system, repo_ref(&name)?, task)
                            .await?;
                    AdminOutput::Report {
                        text: format!(
                            "{} of {name}: {} -> {} bytes\n",
                            task.as_str(),
                            outcome.size_before,
                            outcome.size_after
                        ),
                        data: serde_json::json!({
                            "repository": name,
                            "task": task.as_str(),
                            "ran": outcome.ran,
                            "size_before": outcome.size_before,
                            "size_after": outcome.size_after,
                        }),
                        problems: false,
                    }
                }
                None => {
                    let summary = cove_core::maintenance::run_all(ctx, system, task).await?;
                    AdminOutput::Report {
                        text: format!(
                            "{} on {} repositories ({} failed), {} bytes\n",
                            task.as_str(),
                            summary.repositories,
                            summary.failed,
                            summary.bytes
                        ),
                        data: serde_json::json!({
                            "task": task.as_str(),
                            "repositories": summary.repositories,
                            "failed": summary.failed,
                            "bytes": summary.bytes,
                        }),
                        problems: summary.failed > 0,
                    }
                }
            }
        }
        AdminOp::GiteaImport {
            data_dir,
            database,
            dry_run,
        } => {
            let report = cove_core::migrate::gitea_import::import_gitea_instance(
                ctx,
                system,
                cove_core::migrate::gitea_import::ImportGiteaInstance {
                    data_dir,
                    database,
                    dry_run,
                },
            )
            .await?;
            let mut text = format!(
                "{}users {}/{} (with password {}), organizations {}/{}, repositories {}/{}\n\
                 issues {}/{}, pull requests {}/{}, comments {}/{}, labels {}/{}, milestones {}/{}, \
                 releases {}/{} ({} files), stars {}\n",
                if report.dry_run {
                    "dry run, nothing written\n"
                } else {
                    ""
                },
                report.users_created,
                report.users_found,
                report.users_with_password,
                report.organizations_created,
                report.organizations_found,
                report.repositories_created,
                report.repositories_found,
                report.issues_created,
                report.in_dump.issues,
                report.pulls_created,
                report.in_dump.pulls,
                report.comments_created,
                report.in_dump.comments,
                report.labels_created,
                report.in_dump.labels,
                report.milestones_created,
                report.in_dump.milestones,
                report.releases_created,
                report.in_dump.releases,
                report.assets_created,
                report.stars_created,
            );
            for note in &report.notes {
                text.push_str(&format!("note: {note}\n"));
            }
            AdminOutput::Report {
                text,
                data: serde_json::to_value(&report).unwrap_or_default(),
                problems: false,
            }
        }
        AdminOp::RepoAdopt {
            source,
            tree,
            owner,
            name,
            mode,
            visibility,
        } => {
            let mode = match mode.as_str() {
                "move" => cove_core::repos::AdoptMode::Move,
                "copy" => cove_core::repos::AdoptMode::Copy,
                "hardlink" => cove_core::repos::AdoptMode::Hardlink,
                _ => {
                    return Err(ErrorBody::protocol(
                        "invalid",
                        "mode must be move, copy or hardlink",
                    ));
                }
            };
            let visibility = match visibility.as_str() {
                "public" => cove_core::repos::Visibility::Public,
                "internal" => cove_core::repos::Visibility::Internal,
                "private" => cove_core::repos::Visibility::Private,
                _ => {
                    return Err(ErrorBody::protocol(
                        "invalid",
                        "visibility must be public, internal or private",
                    ));
                }
            };
            let report = cove_core::repos::adopt_repositories(
                ctx,
                system,
                cove_core::repos::AdoptRepositories {
                    source,
                    tree,
                    owner: owner.map(cove_core::users::UserRef::Name),
                    name,
                    mode,
                    visibility,
                },
            )
            .await?;
            let mut text = String::new();
            for repo in &report.adopted {
                text.push_str(&format!("adopted {}\n", repo.full_name));
            }
            for skipped in &report.skipped {
                text.push_str(&format!("skipped {}: {}\n", skipped.path, skipped.reason));
            }
            text.push_str(&format!(
                "{} adopted, {} skipped\n",
                report.adopted.len(),
                report.skipped.len()
            ));
            AdminOutput::Report {
                text,
                data: serde_json::json!({
                    "adopted": report.adopted.iter().map(|r| r.full_name.clone()).collect::<Vec<_>>(),
                    "skipped": report.skipped.iter().map(|s| serde_json::json!({"path": s.path, "reason": s.reason})).collect::<Vec<_>>(),
                }),
                problems: false,
            }
        }
        AdminOp::CheckRepository { repository } => {
            let outcome =
                cove_core::maintenance::check_repository_integrity(ctx, system, repo_ref(&repository)?)
                    .await?;
            AdminOutput::Report {
                text: format!(
                    "{repository}: {} objects checked, {} errors, {} warnings: {}\n",
                    outcome.objects,
                    outcome.errors,
                    outcome.warnings,
                    if outcome.ok { "ok" } else { "DAMAGED" }
                ),
                data: serde_json::json!({
                    "repository": repository,
                    "objects": outcome.objects,
                    "errors": outcome.errors,
                    "warnings": outcome.warnings,
                    "ok": outcome.ok,
                }),
                problems: !outcome.ok,
            }
        }
        AdminOp::AuthLocalPasswords { disabled } => {
            let settings = cove_core::instance::update_instance_settings(
                ctx,
                system,
                cove_core::instance::UpdateInstanceSettings {
                    local_passwords_disabled: Some(disabled),
                    ..Default::default()
                },
            )
            .await?;
            AdminOutput::LocalPasswords {
                disabled: settings.local_passwords_disabled,
            }
        }
    };
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_have_a_flat_json_form() {
        let op = AdminOp::UserCreate {
            name: "alice".into(),
            email: "alice@example.com".into(),
            display_name: None,
            admin: true,
            password: Some(Secret::new("correct horse")),
        };
        let json = serde_json::to_value(&op).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "op": "user_create",
                "name": "alice",
                "email": "alice@example.com",
                "admin": true,
                "password": "correct horse"
            })
        );
        assert_eq!(serde_json::from_value::<AdminOp>(json).unwrap(), op);
        let disable: AdminOp = serde_json::from_str(r#"{"op":"user_disable","user":"bob"}"#).unwrap();
        assert_eq!(disable, AdminOp::UserDisable { user: "bob".into() });
        assert_eq!(disable.name(), "user_disable");
        assert!(serde_json::from_str::<AdminOp>(r#"{"op":"repo_delete","repo":"x"}"#).is_err());
    }

    #[test]
    fn secrets_are_not_shown() {
        let op = AdminOp::UserResetPassword {
            user: "alice".into(),
            password: Secret::new("hunter2hunter2"),
        };
        let shown = format!("{op:?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        assert!(shown.contains("Secret(***)"), "{shown}");
    }

    #[test]
    fn service_errors_keep_their_codes() {
        let body = ErrorBody::from(Error::conflict(cove_core::codes::NAME_TAKEN));
        assert_eq!(body.code, "conflict");
        assert_eq!(body.conflict.as_deref(), Some("name_taken"));
        let body = ErrorBody::from(Error::invalid("email", cove_core::codes::INVALID));
        assert_eq!(
            body.fields,
            [FieldErrorBody {
                field: "email".into(),
                code: "invalid".into()
            }]
        );
        assert_eq!(
            serde_json::to_value(ErrorBody::from(Error::NotFound)).unwrap(),
            serde_json::json!({"code": "not_found"})
        );
    }
}
