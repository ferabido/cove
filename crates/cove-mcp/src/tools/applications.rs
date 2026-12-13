//! The OAuth tools of the `applications` toolset (E03.17): register, list, change and delete the
//! applications (OAuth clients) of a user, an organization or the instance, and list and revoke the
//! grants users gave them.
//!
//! A client secret is shown exactly once, in the result of `create_oauth_application` or
//! `rotate_oauth_application_secret`; it is never stored, so a retry with the same `idempotency_key`
//! returns the application without it.

use cove_core::oauth::{
    self, ApplicationInfo, ApplicationOwner, ApplicationQuery, CreateApplication, GrantInfo, GrantQuery,
    OwnerKind, UpdateApplication,
};
use cove_core::orgs::OrgRef;
use cove_core::users::UserRef;
use cove_core::{Access, ApplicationId, GrantId, Scope, ScopeCategory, codes, idempotency};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::check_confirm;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Organization),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const WRITE_SCOPES: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Organization),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];
const GRANT_READ_SCOPES: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const GRANT_WRITE_SCOPES: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];

/// `list_oauth_applications`.
pub const LIST_OAUTH_APPLICATIONS: ToolSpec = ToolSpec {
    name: "list_oauth_applications",
    title: "List OAuth applications",
    description: "List the OAuth applications (clients) of a user, an organization or the instance, oldest first, one page at a time. Default: your own. Organization owners see their organization's, administrators the instance's. Never shows secrets.",
    toolset: "applications",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `create_oauth_application`.
pub const CREATE_OAUTH_APPLICATION: ToolSpec = ToolSpec {
    name: "create_oauth_application",
    title: "Register an OAuth application",
    description: "Register an OAuth application (client) for yourself, an organization you own, or the instance (administrators). A confidential application gets a client secret, returned once in `secret` and never readable again: hand it to its owner at once. Redirect addresses are matched exactly. Pass idempotency_key to make a retry safe; a retry returns the application without its secret.",
    toolset: "applications",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `update_oauth_application`.
pub const UPDATE_OAUTH_APPLICATION: ToolSpec = ToolSpec {
    name: "update_oauth_application",
    title: "Change an OAuth application",
    description: "Change the name or the redirect addresses of an OAuth application. Grants and tokens already issued stay valid. A public application cannot become confidential: register another.",
    toolset: "applications",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `rotate_oauth_application_secret`.
pub const ROTATE_OAUTH_APPLICATION_SECRET: ToolSpec = ToolSpec {
    name: "rotate_oauth_application_secret",
    title: "Rotate an OAuth client secret",
    description: "Make a new client secret for a confidential OAuth application. The old secret stops working at once; the new one is returned once in `secret` and cannot be read again. Tokens already issued stay valid.",
    toolset: "applications",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `delete_oauth_application`.
pub const DELETE_OAUTH_APPLICATION: ToolSpec = ToolSpec {
    name: "delete_oauth_application",
    title: "Delete an OAuth application",
    description: "Delete an OAuth application with every grant users gave it: all its access and refresh tokens stop working at once. Cannot be undone. Give confirm with the application's name.",
    toolset: "applications",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// `list_oauth_grants`.
pub const LIST_OAUTH_GRANTS: ToolSpec = ToolSpec {
    name: "list_oauth_grants",
    title: "List connected applications",
    description: "List the OAuth grants (connected applications) of a user, oldest first, one page at a time: which application may act for the user with which scopes. Default: your own; administrators may name another user. Use revoke_oauth_grant to end one.",
    toolset: "applications",
    effect: Effect::Read,
    open_world: false,
    scopes: GRANT_READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `revoke_oauth_grant`.
pub const REVOKE_OAUTH_GRANT: ToolSpec = ToolSpec {
    name: "revoke_oauth_grant",
    title: "Revoke a connected application",
    description: "Revoke an OAuth grant: every access and refresh token the application got through it stops working at once, and the application has to ask the user again. Give confirm with the application's name. Revoking the grant you are connected with ends your access.",
    toolset: "applications",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: GRANT_WRITE_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_OAUTH_APPLICATIONS, list_oauth_applications)
        .add(CREATE_OAUTH_APPLICATION, create_oauth_application)
        .add(UPDATE_OAUTH_APPLICATION, update_oauth_application)
        .add(ROTATE_OAUTH_APPLICATION_SECRET, rotate_oauth_application_secret)
        .add(DELETE_OAUTH_APPLICATION, delete_oauth_application)
        .add(LIST_OAUTH_GRANTS, list_oauth_grants)
        .add(REVOKE_OAUTH_GRANT, revoke_oauth_grant);
}

/// Whose applications.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKindArg {
    User,
    Organization,
    Instance,
}

/// The owner of applications: a kind and, for an organization or another user, its name or id.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OwnerArg {
    /// `user`, `organization` or `instance`.
    pub kind: OwnerKindArg,
    /// The user or organization, by name or id. Required for an organization; for `user` only
    /// administrators may name another user than themselves; not allowed for `instance`.
    #[serde(default)]
    pub name: Option<UserArg>,
}

fn owner(arg: Option<OwnerArg>) -> Result<Option<ApplicationOwner>, ToolError> {
    let Some(arg) = arg else { return Ok(None) };
    Ok(Some(match (arg.kind, arg.name) {
        (OwnerKindArg::Instance, None) => ApplicationOwner::Instance,
        (OwnerKindArg::Instance, Some(_)) => return Err(ToolError::invalid("owner", codes::INVALID)),
        (OwnerKindArg::User, None) => return Ok(None),
        (OwnerKindArg::User, Some(user)) => ApplicationOwner::User(UserRef::from(user)),
        (OwnerKindArg::Organization, Some(UserArg::Id(id))) => {
            ApplicationOwner::Organization(OrgRef::Id(cove_core::UserId::new(id)))
        }
        (OwnerKindArg::Organization, Some(UserArg::Name(name))) => {
            ApplicationOwner::Organization(OrgRef::Name(name))
        }
        (OwnerKindArg::Organization, None) => return Err(ToolError::invalid("owner", codes::REQUIRED)),
    }))
}

/// Input of `list_oauth_applications`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListApplicationsInput {
    /// Whose applications; default yourself.
    #[serde(default)]
    pub owner: Option<OwnerArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most applications on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `create_oauth_application`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateApplicationInput {
    /// The name users see when they are asked to approve the application; at most 100 characters; unique
    /// per owner without regard to case.
    pub name: String,
    /// The redirect addresses, 1 to 10: `https`, `http` to a loopback address (`http://127.0.0.1/cb`
    /// accepts any port) or an app's own scheme; no fragment. Matched exactly.
    #[schemars(length(min = 1, max = 10))]
    pub redirect_uris: Vec<String>,
    /// A confidential application has a secret and authenticates with it; a public one (a command-line or
    /// desktop tool that cannot keep a secret) relies on PKCE alone. Default false.
    #[serde(default)]
    pub confidential: bool,
    /// Whose application; default yourself.
    #[serde(default)]
    pub owner: Option<OwnerArg>,
    /// A string you choose (at most 64 characters). A repeat of this call with the same key within 24
    /// hours does not register another application and does not return the secret again.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// Input of `update_oauth_application`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateApplicationInput {
    /// The application's id.
    pub application: i64,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// The new complete list of redirect addresses (1 to 10).
    #[serde(default)]
    #[schemars(length(min = 1, max = 10))]
    pub redirect_uris: Option<Vec<String>>,
}

/// Input of `rotate_oauth_application_secret`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationIdInput {
    /// The application's id.
    pub application: i64,
}

/// Input of `delete_oauth_application`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteApplicationInput {
    /// The application's id.
    pub application: i64,
    /// The application's name, to confirm which one is deleted. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `list_oauth_grants`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListGrantsInput {
    /// Whose grants: a user name or id. Administrators only; default yourself.
    #[serde(default)]
    pub user: Option<UserArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most grants on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `revoke_oauth_grant`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeGrantInput {
    /// The grant's id, from list_oauth_grants.
    pub grant: i64,
    /// The application's name, to confirm which grant is revoked. A wrong name changes nothing.
    pub confirm: String,
}

/// An OAuth application, without its secret.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ApplicationView {
    /// The stable id.
    pub id: i64,
    /// `user`, `organization` or `instance`.
    pub owner_kind: String,
    /// The owning user or organization's id; absent for the instance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<i64>,
    /// The name (user content).
    pub name: Untrusted,
    /// The public client id, for the client's configuration.
    pub client_id: String,
    /// Whether it has a secret (a confidential client).
    pub confidential: bool,
    /// The registered redirect addresses.
    pub redirect_uris: Vec<String>,
    /// When it was registered (RFC 3339, UTC).
    pub created_at: String,
    /// When it was last changed (RFC 3339, UTC).
    pub updated_at: String,
}

fn kind_text(kind: OwnerKind) -> &'static str {
    match kind {
        OwnerKind::User => "user",
        OwnerKind::Organization => "organization",
        OwnerKind::Instance => "instance",
    }
}

impl From<ApplicationInfo> for ApplicationView {
    fn from(app: ApplicationInfo) -> ApplicationView {
        ApplicationView {
            id: app.id.get(),
            owner_kind: kind_text(app.owner.kind).to_owned(),
            owner_id: app.owner.id.map(|id| id.get()),
            name: Untrusted::new(app.name),
            client_id: app.client_id,
            confidential: app.confidential,
            redirect_uris: app.redirect_uris,
            created_at: app.created_at.to_string(),
            updated_at: app.updated_at.to_string(),
        }
    }
}

/// The result of `create_oauth_application` and `rotate_oauth_application_secret`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CreatedApplicationView {
    /// The application.
    pub application: ApplicationView,
    /// SECRET: the client secret of a confidential application. Shown only in this result, never again; do
    /// not log or repeat it, give it to its owner. Absent for a public client and when this call repeated an
    /// earlier one with the same idempotency_key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// True when the call repeated an earlier one (same idempotency_key): the application already existed
    /// and the secret is not available; rotate it to get a new one.
    pub already_created: bool,
}

impl ToolOutput for CreatedApplicationView {}

impl ToolOutput for ApplicationView {}

/// A grant, as listed.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GrantView {
    /// The stable id.
    pub id: i64,
    /// The user who consented.
    pub user_id: i64,
    /// The application's id.
    pub application_id: i64,
    /// The application's name (user content).
    pub application_name: Untrusted,
    /// The application's public client id.
    pub client_id: String,
    /// The scopes it has through this grant, like `write:issue`.
    pub scopes: Vec<String>,
    /// The ids of the repositories the grant is restricted to; absent when it is not restricted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restricted_to_repository_ids: Option<Vec<i64>>,
    /// When the user consented (RFC 3339, UTC).
    pub created_at: String,
}

impl From<GrantInfo> for GrantView {
    fn from(grant: GrantInfo) -> GrantView {
        GrantView {
            id: grant.id.get(),
            user_id: grant.user.get(),
            application_id: grant.application.id.get(),
            application_name: Untrusted::new(grant.application.name),
            client_id: grant.application.client_id,
            scopes: grant.scopes.to_vec().iter().map(ToString::to_string).collect(),
            restricted_to_repository_ids: grant
                .repositories
                .map(|list| list.iter().map(|repo| repo.get()).collect()),
            created_at: grant.created_at.to_string(),
        }
    }
}

async fn list_oauth_applications(
    call: ToolCall,
    input: ListApplicationsInput,
) -> Result<Listing<ApplicationView>, ToolError> {
    let query = ApplicationQuery {
        owner: owner(input.owner)?,
    };
    call.page(
        input.cursor,
        input.limit,
        |page| oauth::list_applications(call.ctx(), call.actor(), query.clone(), page),
        ApplicationView::from,
    )
    .await
}

async fn create_oauth_application(
    call: ToolCall,
    input: CreateApplicationInput,
) -> Result<CreatedApplicationView, ToolError> {
    const TOOL: &str = "create_oauth_application";
    if let Some(key) = &input.idempotency_key
        && let Some(id) = idempotency::find(call.ctx(), call.actor(), TOOL, key).await?
    {
        match oauth::get_application(call.ctx(), call.actor(), ApplicationId::new(id)).await {
            Ok(app) => {
                return Ok(CreatedApplicationView {
                    application: app.into(),
                    secret: None,
                    already_created: true,
                });
            }
            // Deleted since: the key no longer stands for an application.
            Err(cove_core::Error::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let created = oauth::create_application(
        call.ctx(),
        call.actor(),
        CreateApplication {
            owner: owner(input.owner)?,
            name: input.name,
            redirect_uris: input.redirect_uris,
            confidential: input.confidential,
        },
    )
    .await?;
    if let Some(key) = &input.idempotency_key {
        idempotency::remember(call.ctx(), call.actor(), TOOL, key, created.application.id.get()).await?;
    }
    Ok(CreatedApplicationView {
        secret: created.secret.as_ref().map(|secret| secret.expose().to_owned()),
        application: created.application.into(),
        already_created: false,
    })
}

async fn update_oauth_application(
    call: ToolCall,
    input: UpdateApplicationInput,
) -> Result<ApplicationView, ToolError> {
    let app = oauth::update_application(
        call.ctx(),
        call.actor(),
        UpdateApplication {
            application: ApplicationId::new(input.application),
            name: input.name,
            redirect_uris: input.redirect_uris,
        },
    )
    .await?;
    Ok(app.into())
}

async fn rotate_oauth_application_secret(
    call: ToolCall,
    input: ApplicationIdInput,
) -> Result<CreatedApplicationView, ToolError> {
    let created =
        oauth::rotate_application_secret(call.ctx(), call.actor(), ApplicationId::new(input.application))
            .await?;
    Ok(CreatedApplicationView {
        secret: created.secret.as_ref().map(|secret| secret.expose().to_owned()),
        application: created.application.into(),
        already_created: false,
    })
}

/// The result of `delete_oauth_application` and `revoke_oauth_grant`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Removed {
    /// The id of the deleted application or revoked grant.
    pub id: i64,
    /// What happened and how to go on.
    pub message: String,
}

impl ToolOutput for Removed {}

async fn delete_oauth_application(
    call: ToolCall,
    input: DeleteApplicationInput,
) -> Result<Removed, ToolError> {
    let id = ApplicationId::new(input.application);
    let app = oauth::get_application(call.ctx(), call.actor(), id).await?;
    check_confirm(&input.confirm, &app.name)?;
    oauth::delete_application(call.ctx(), call.actor(), id).await?;
    Ok(Removed {
        id: id.get(),
        message: "The application is deleted; its grants and tokens no longer work. It cannot be restored: register it again if needed."
            .to_owned(),
    })
}

async fn list_oauth_grants(call: ToolCall, input: ListGrantsInput) -> Result<Listing<GrantView>, ToolError> {
    let query = GrantQuery {
        user: input.user.map(UserRef::from),
    };
    call.page(
        input.cursor,
        input.limit,
        |page| oauth::list_grants(call.ctx(), call.actor(), query.clone(), page),
        GrantView::from,
    )
    .await
}

async fn revoke_oauth_grant(call: ToolCall, input: RevokeGrantInput) -> Result<Removed, ToolError> {
    let id = GrantId::new(input.grant);
    let grant = oauth::get_grant(call.ctx(), call.actor(), id).await?;
    check_confirm(&input.confirm, &grant.application.name)?;
    oauth::revoke_grant(call.ctx(), call.actor(), id).await?;
    Ok(Removed {
        id: id.get(),
        message: "The grant is revoked: the application's access and refresh tokens no longer work. It has to ask the user again."
            .to_owned(),
    })
}
