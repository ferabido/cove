//! The token tools of the `users` toolset (E03.7): `create_token`, `list_tokens`, `revoke_token`.
//!
//! A token's value is shown exactly once, in the result of `create_token`, and is never stored (not even
//! for idempotency): a retry with the same `idempotency_key` returns the token's data without the value.

use cove_core::repos::{self, RepoRef};
use cove_core::tokens::{self, CreateToken, TokenInfo, TokenQuery};
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory, Scopes, Timestamp, TokenId, codes, idempotency};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const WRITE_SCOPES: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];

/// `create_token`.
pub const CREATE_TOKEN: ToolSpec = ToolSpec {
    name: "create_token",
    title: "Create a token",
    description: "Create an access token for yourself, or for another user as an administrator. The result holds the token's value in `secret`: it is shown only once and cannot be read again, so hand it to its owner at once. A token cannot have more scopes than the token creating it. Pass idempotency_key to make a retry safe; a retry returns the token without its secret.",
    toolset: "users",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_tokens`.
pub const LIST_TOKENS: ToolSpec = ToolSpec {
    name: "list_tokens",
    title: "List tokens",
    description: "List access tokens, oldest first, one page at a time: your own, or another user's as an administrator. Shows names, scopes and expiry, never values. Use revoke_token to remove one.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `revoke_token`.
pub const REVOKE_TOKEN: ToolSpec = ToolSpec {
    name: "revoke_token",
    title: "Revoke a token",
    description: "Revoke an access token by id: it stops working at once and cannot be restored (create a new one). Give confirm with the token's name. Revoking the token you are connected with ends your access.",
    toolset: "users",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(CREATE_TOKEN, create_token)
        .add(LIST_TOKENS, list_tokens)
        .add(REVOKE_TOKEN, revoke_token);
}

/// Input of `create_token`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateTokenInput {
    /// The token's name, at most 100 characters; unique per user without regard to case.
    pub name: String,
    /// The scopes: `all`, or `read:<category>` / `write:<category>` with a category such as `repository`,
    /// `user`, `issue`, `organization`, `admin`. At least one.
    #[schemars(length(min = 1))]
    pub scopes: Vec<String>,
    /// The owner: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
    /// Restrict the token to these repositories (id, or owner and name); omit for no restriction.
    #[serde(default)]
    pub repositories: Option<Vec<RepositoryArg>>,
    /// The token may only read, whatever its scopes say; default false.
    #[serde(default)]
    pub read_only: bool,
    /// When the token stops working (RFC 3339, UTC, in the future); omit for never.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// A string you choose (at most 64 characters). A repeat of this call with the same key within 24
    /// hours does not create another token and does not return the secret again.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Input of `list_tokens`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTokensInput {
    /// Whose tokens: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most tokens on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `revoke_token`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeTokenInput {
    /// The token's id, from create_token or list_tokens.
    pub token: i64,
    /// The token's name, to confirm which token is revoked. A wrong name changes nothing.
    pub confirm: String,
}

/// A token, without its value.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TokenView {
    /// The stable id.
    pub id: i64,
    /// The owner's user id.
    pub user_id: i64,
    /// The name (user content).
    pub name: Untrusted,
    /// The start of the value, to recognize the token: `cove_` and 8 characters.
    pub prefix: String,
    /// The scopes, like `write:repository`.
    pub scopes: Vec<String>,
    /// The token may only read, whatever its scopes say.
    pub read_only: bool,
    /// The ids of the repositories the token is restricted to; absent when it is not restricted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restricted_to_repository_ids: Option<Vec<i64>>,
    /// When it expires (RFC 3339, UTC); absent when never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// When it was created (RFC 3339, UTC).
    pub created_at: String,
    /// When it was last used, to the minute; absent when never.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

impl From<TokenInfo> for TokenView {
    fn from(token: TokenInfo) -> TokenView {
        TokenView {
            id: token.id.get(),
            user_id: token.user.get(),
            name: Untrusted::new(token.name),
            prefix: token.prefix,
            scopes: token.scopes.to_vec().iter().map(ToString::to_string).collect(),
            read_only: token.read_only,
            restricted_to_repository_ids: token
                .repositories
                .map(|list| list.iter().map(|repo| repo.get()).collect()),
            expires_at: token.expires_at.map(|at| at.to_string()),
            created_at: token.created_at.to_string(),
            last_used_at: token.last_used_at.map(|at| at.to_string()),
        }
    }
}

/// The result of `create_token`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CreatedTokenView {
    /// The token.
    pub token: TokenView,
    /// SECRET: the token's value. Shown only in this result, never again; do not log or repeat it, give it
    /// to its owner. Absent when this call repeated an earlier one with the same idempotency_key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// True when the call repeated an earlier one (same idempotency_key): the token already existed and the
    /// secret is not available; revoke the token and create another if it was lost.
    pub already_created: bool,
}

impl ToolOutput for CreatedTokenView {}

async fn create_token(call: ToolCall, input: CreateTokenInput) -> Result<CreatedTokenView, ToolError> {
    const TOOL: &str = "create_token";
    if let Some(key) = &input.idempotency_key
        && let Some(id) = idempotency::find(call.ctx(), call.actor(), TOOL, key).await?
    {
        match tokens::get_token(call.ctx(), call.actor(), TokenId::new(id)).await {
            Ok(token) => {
                return Ok(CreatedTokenView {
                    token: token.into(),
                    secret: None,
                    already_created: true,
                });
            }
            // Revoked since: the key no longer stands for a token; create a new one.
            Err(cove_core::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let scopes =
        Scopes::parse(&input.scopes.join(",")).map_err(|_| ToolError::invalid("scopes", codes::INVALID))?;
    let expires_at = input
        .expires_at
        .as_deref()
        .map(|text| text.parse::<Timestamp>())
        .transpose()
        .map_err(|_| ToolError::invalid("expires_at", codes::INVALID))?;
    let repositories = match input.repositories {
        None => None,
        Some(list) => {
            let mut ids = Vec::with_capacity(list.len());
            for repository in list {
                let repo = repos::get_repository(call.ctx(), call.actor(), RepoRef::from(repository))
                    .await
                    .map_err(|error| match error {
                        cove_core::Error::NotFound => {
                            ToolError::invalid("repositories", codes::UNKNOWN_REPOSITORY)
                        }
                        other => other.into(),
                    })?;
                ids.push(repo.id);
            }
            Some(ids)
        }
    };
    let created = tokens::create_token(
        call.ctx(),
        call.actor(),
        CreateToken {
            user: input.user.map(UserRef::from),
            name: input.name,
            scopes,
            expires_at,
            repositories,
            read_only: input.read_only,
        },
    )
    .await?;
    if let Some(key) = &input.idempotency_key {
        idempotency::remember(call.ctx(), call.actor(), TOOL, key, created.token.id.get()).await?;
    }
    Ok(CreatedTokenView {
        secret: Some(created.secret.expose().to_owned()),
        token: created.token.into(),
        already_created: false,
    })
}

async fn list_tokens(call: ToolCall, input: ListTokensInput) -> Result<Listing<TokenView>, ToolError> {
    let query = TokenQuery {
        user: input.user.map(UserRef::from),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| tokens::list_tokens(call.ctx(), call.actor(), query.clone(), page),
        TokenView::from,
    )
    .await
}

/// The result of `revoke_token`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Revoked {
    /// The id of the revoked token.
    pub id: i64,
    /// What happened and how to go on.
    pub message: String,
}

impl ToolOutput for Revoked {}

async fn revoke_token(call: ToolCall, input: RevokeTokenInput) -> Result<Revoked, ToolError> {
    let id = TokenId::new(input.token);
    let token = tokens::get_token(call.ctx(), call.actor(), id).await?;
    check_confirm(&input.confirm, &token.name)?;
    tokens::revoke_token(call.ctx(), call.actor(), id).await?;
    Ok(Revoked {
        id: id.get(),
        message:
            "The token is revoked and no longer works. It cannot be restored; create a new one if needed."
                .to_owned(),
    })
}
