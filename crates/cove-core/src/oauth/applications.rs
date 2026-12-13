//! Applications (OAuth clients): register, list, look up, change, rotate the secret of and delete them
//! (E03.17). The owner is a user, an organization (its owners manage them) or the instance (administrators).

use crate::security_log::{NewEntry, kinds};
use cove_store::Timestamp;
use cove_store::ids::{ApplicationId, UserId};
use cove_store::oauth::{self as store, ApplicationRow, ListApplications, NewApplication};
use cove_store::orgs as org_store;
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use super::policy::{self, Owner};
use super::rules;
use super::secret::{self, ClientSecret};
use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::orgs::OrgRef;
use crate::page::{Cursor, Page, PageRequest};
use crate::tokens::hash_secret;
use crate::users::UserRef;

const APPLICATIONS_LIST: &str = "oauth_applications";

/// Whose an application is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKind {
    /// A user.
    User,
    /// An organization.
    Organization,
    /// The instance itself.
    Instance,
}

impl OwnerKind {
    fn as_db(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Organization => "organization",
            Self::Instance => "instance",
        }
    }

    fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "user" => Ok(Self::User),
            "organization" => Ok(Self::Organization),
            "instance" => Ok(Self::Instance),
            other => {
                tracing::error!(kind = other, "unknown application owner kind in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// Who owns an application, as named in an input. In JSON `{"user": "alice"}`, `{"organization": "acme"}`
/// or `"instance"`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationOwner {
    /// A user.
    User(UserRef),
    /// An organization.
    Organization(OrgRef),
    /// The instance (administrators only).
    Instance,
}

/// The owner of an application, as listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OwnerInfo {
    /// The kind.
    pub kind: OwnerKind,
    /// The user or organization; `None` for the instance.
    pub id: Option<UserId>,
}

/// An application as listed: everything but its secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ApplicationInfo {
    /// The id.
    pub id: ApplicationId,
    /// The owner.
    pub owner: OwnerInfo,
    /// The name (user content).
    pub name: String,
    /// The public client id.
    pub client_id: String,
    /// Whether the application has a secret (otherwise it is a public client).
    pub confidential: bool,
    /// The registered redirect URIs.
    pub redirect_uris: Vec<String>,
    /// When it was registered.
    pub created_at: Timestamp,
    /// When it was last changed.
    pub updated_at: Timestamp,
}

/// The result of [`create_application`] and [`rotate_application_secret`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CreatedApplication {
    /// The application.
    pub application: ApplicationInfo,
    /// The client secret of a confidential application, shown only now; `None` for a public client.
    pub secret: Option<ClientSecret>,
}

/// Input of [`create_application`]. Build it with `..Default::default()`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CreateApplication {
    /// Whose application: by default the acting user's.
    #[serde(default)]
    pub owner: Option<ApplicationOwner>,
    /// The name: not empty, at most [`rules::APPLICATION_NAME_MAX_LEN`] characters, no control characters.
    /// Unique per owner without regard to case. Shown to users on the consent page.
    pub name: String,
    /// The redirect URIs (at least one, at most [`rules::REDIRECT_URIS_MAX`]): `https`, `http` to a
    /// loopback address, or an app's own scheme; no fragment. Matched exactly.
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    /// A confidential client has a secret and authenticates with it; a public client (a native or
    /// command-line app, which cannot keep a secret) relies on PKCE alone.
    #[serde(default)]
    pub confidential: bool,
}

/// Input of [`update_application`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateApplication {
    /// The application.
    pub application: ApplicationId,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// The new complete list of redirect URIs.
    #[serde(default)]
    pub redirect_uris: Option<Vec<String>>,
}

/// Filter of [`list_applications`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ApplicationQuery {
    /// Whose applications: by default the acting user's.
    #[serde(default)]
    pub owner: Option<ApplicationOwner>,
}

/// The owner an input names, resolved and existing.
async fn resolve_owner(ctx: &Ctx, actor: &Actor, owner: Option<ApplicationOwner>) -> Result<Owner, Error> {
    let reader = ctx.store().reader();
    match owner {
        None => match policy::acting_user(actor)? {
            Some(id) => Ok(Owner {
                kind: OwnerKind::User,
                id: Some(id),
            }),
            None => Err(Error::invalid("owner", codes::REQUIRED)),
        },
        Some(ApplicationOwner::Instance) => Ok(Owner {
            kind: OwnerKind::Instance,
            id: None,
        }),
        Some(ApplicationOwner::User(user)) => {
            policy::acting_user(actor)?;
            let row = match user {
                UserRef::Id(id) => user_store::get(reader, id).await?,
                UserRef::Name(name) => user_store::get_by_lower_name(reader, &name.to_lowercase()).await?,
            };
            Ok(Owner {
                kind: OwnerKind::User,
                id: Some(row.ok_or(Error::NotFound)?.id),
            })
        }
        Some(ApplicationOwner::Organization(org)) => {
            policy::acting_user(actor)?;
            let viewer = actor.user_id();
            let row = match org {
                OrgRef::Id(id) => org_store::get(reader, id, viewer).await?,
                OrgRef::Name(name) => {
                    org_store::get_by_lower_name(reader, &name.to_lowercase(), viewer).await?
                }
            };
            Ok(Owner {
                kind: OwnerKind::Organization,
                id: Some(row.ok_or(Error::NotFound)?.id),
            })
        }
    }
}

async fn check_owner(
    ctx: &Ctx,
    actor: &Actor,
    owner: Owner,
    access: Access,
    existing: bool,
) -> Result<(), Error> {
    let owns_org = match (owner.kind, owner.id, policy::acting_user(actor)?) {
        (OwnerKind::Organization, Some(org), Some(user)) => {
            org_store::is_owner(ctx.store().reader(), org, user).await?
        }
        _ => false,
    };
    policy::owner_access(actor, owner, owns_org, access, existing)
}

fn owner_of(row: &ApplicationRow) -> Result<Owner, Error> {
    Ok(Owner {
        kind: OwnerKind::from_db(&row.owner_kind)?,
        id: row.owner_id,
    })
}

fn info(row: ApplicationRow, redirect_uris: Vec<String>) -> Result<ApplicationInfo, Error> {
    Ok(ApplicationInfo {
        id: row.id,
        owner: OwnerInfo {
            kind: OwnerKind::from_db(&row.owner_kind)?,
            id: row.owner_id,
        },
        name: row.name,
        client_id: row.client_id,
        confidential: row.confidential,
        redirect_uris,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

/// Checks and cleans a list of redirect URIs: at least one, at most [`rules::REDIRECT_URIS_MAX`], each
/// valid; duplicates are removed.
fn check_redirect_uris(v: &mut Validation, uris: Vec<String>) -> Vec<String> {
    let mut clean: Vec<String> = Vec::with_capacity(uris.len());
    for uri in uris {
        let uri = uri.trim().to_owned();
        if !clean.contains(&uri) {
            clean.push(uri);
        }
    }
    if clean.is_empty() {
        v.check("redirect_uris", Err(codes::REQUIRED));
    } else if clean.len() > rules::REDIRECT_URIS_MAX {
        v.check("redirect_uris", Err(codes::TOO_LONG));
    } else if let Some(code) = clean.iter().find_map(|uri| rules::check_redirect_uri(uri).err()) {
        v.check("redirect_uris", Err(code));
    }
    clean
}

/// Registers an application for a user, an organization or the instance, and returns it with its client
/// secret when it is confidential (shown only here).
///
/// Users register their own, organization owners their organization's, administrators and `System` any, and
/// the instance's. A token needs `write:user`, `write:organization` or `write:admin` accordingly.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the user or organization, or not the actor's);
/// `Invalid` on `owner` (`required`), `name` (`required`, `too_long`, `invalid`), `redirect_uris`
/// (`required`, `too_long`, `invalid`, `not_allowed`); `Conflict` with [`codes::NAME_TAKEN`].
pub async fn create_application(
    ctx: &Ctx,
    actor: &Actor,
    input: CreateApplication,
) -> Result<CreatedApplication, Error> {
    policy::acting_user(actor)?;
    let owner = resolve_owner(ctx, actor, input.owner).await?;
    check_owner(ctx, actor, owner, Access::Write, false).await?;
    let name = input.name.trim();
    let mut v = Validation::new();
    v.check("name", rules::check_name(name));
    let uris = check_redirect_uris(&mut v, input.redirect_uris);
    v.finish()?;

    let secret = input.confidential.then(ClientSecret::generate).transpose()?;
    let secret_hash = secret.as_ref().map(|secret| hash_secret(secret.expose()));
    let client_id = secret::new_client_id()?;
    let lower_name = name.to_lowercase();

    let mut uow = ctx.write(actor).await?;
    if store::application_name_taken(uow.tx(), owner.kind.as_db(), owner.id, &lower_name, None).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    let now = uow.now();
    let id = store::insert_application(
        uow.tx(),
        &NewApplication {
            owner_kind: owner.kind.as_db(),
            owner_id: owner.id,
            name,
            lower_name: &lower_name,
            client_id: &client_id,
            secret_hash: secret_hash.as_deref(),
            now,
        },
    )
    .await?;
    store::set_redirect_uris(uow.tx(), id, &uris).await?;
    uow.audit(NewEntry::new(kinds::APPLICATION_CREATED).detail("application_id", id.get()));
    uow.commit().await?;
    tracing::debug!(application = %id, "OAuth application registered");
    Ok(CreatedApplication {
        application: ApplicationInfo {
            id,
            owner: OwnerInfo {
                kind: owner.kind,
                id: owner.id,
            },
            name: name.to_owned(),
            client_id,
            confidential: secret.is_some(),
            redirect_uris: uris,
            created_at: now,
            updated_at: now,
        },
        secret,
    })
}

/// Lists the applications of an owner (no secrets), oldest first, one page at a time.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`, `owner` (`required`).
pub async fn list_applications(
    ctx: &Ctx,
    actor: &Actor,
    query: ApplicationQuery,
    page: PageRequest,
) -> Result<Page<ApplicationInfo>, Error> {
    policy::acting_user(actor)?;
    let owner = resolve_owner(ctx, actor, query.owner).await?;
    check_owner(ctx, actor, owner, Access::Read, false).await?;
    let after: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(APPLICATIONS_LIST))
        .transpose()?;
    let limit = page.limit();
    let mut read = ctx.store().read().await?;
    let rows = store::list_applications(
        &mut read,
        &ListApplications {
            owner_kind: owner.kind.as_db(),
            owner_id: owner.id,
            after: after.map(ApplicationId::new),
            limit: limit + 1,
        },
    )
    .await?;
    let shown: Vec<ApplicationId> = rows.iter().take(limit as usize).map(|row| row.id).collect();
    let uris = store::redirect_uris_of(&mut read, &shown).await?;
    drop(read);
    let items = rows
        .into_iter()
        .map(|row| {
            let list = uris
                .iter()
                .filter(|(application, _)| *application == row.id)
                .map(|(_, uri)| uri.clone())
                .collect();
            Ok((row.id.get(), info(row, list)?))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(APPLICATIONS_LIST, key),
        |(_, item)| item,
    ))
}

/// Loads an application the actor may read or change; others learn `NotFound`.
async fn load(ctx: &Ctx, actor: &Actor, id: ApplicationId, access: Access) -> Result<ApplicationRow, Error> {
    policy::acting_user(actor)?;
    let row = store::get_application(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    let owner = owner_of(&row)?;
    // Whoever is not entitled learns NotFound; a token without the scope learns Forbidden.
    check_owner(ctx, actor, owner, access, true).await?;
    Ok(row)
}

/// One application (no secret). Visible to whoever may list its owner's applications.
///
/// Errors: `Unauthenticated`, `Forbidden` (a token without the scope), `NotFound`.
pub async fn get_application(ctx: &Ctx, actor: &Actor, id: ApplicationId) -> Result<ApplicationInfo, Error> {
    let row = load(ctx, actor, id, Access::Read).await?;
    let uris = store::redirect_uris(ctx.store().reader(), row.id).await?;
    info(row, uris)
}

/// Changes the name and the redirect URIs of an application. Grants and tokens already issued stay. A
/// public client cannot become confidential or the reverse: register another.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `name`, `redirect_uris`; `Conflict`
/// with [`codes::NAME_TAKEN`].
pub async fn update_application(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateApplication,
) -> Result<ApplicationInfo, Error> {
    let row = load(ctx, actor, input.application, Access::Write).await?;
    let name = input.name.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(name) = name {
        v.check("name", rules::check_name(name));
    }
    let uris = input.redirect_uris.map(|uris| check_redirect_uris(&mut v, uris));
    v.finish()?;
    let owner = owner_of(&row)?;

    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let mut current = info(row.clone(), store::redirect_uris(uow.tx(), row.id).await?)?;
    if let Some(name) = name.filter(|name| *name != row.name) {
        let lower_name = name.to_lowercase();
        if store::application_name_taken(uow.tx(), owner.kind.as_db(), owner.id, &lower_name, Some(row.id))
            .await?
        {
            return Err(Error::conflict(codes::NAME_TAKEN));
        }
        store::rename_application(uow.tx(), row.id, name, &lower_name, now).await?;
        current.name = name.to_owned();
        current.updated_at = now;
    }
    if let Some(uris) = uris.filter(|uris| *uris != current.redirect_uris) {
        store::set_redirect_uris(uow.tx(), row.id, &uris).await?;
        store::touch_application(uow.tx(), row.id, now).await?;
        current.redirect_uris = uris;
        current.updated_at = now;
    }
    uow.audit(NewEntry::new(kinds::APPLICATION_UPDATED).detail("application_id", row.id.get()));
    uow.commit().await?;
    Ok(current)
}

/// Makes a new client secret for a confidential application; the old one stops working at once. The new
/// secret is shown only here.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (also for a public client, which has no secret).
pub async fn rotate_application_secret(
    ctx: &Ctx,
    actor: &Actor,
    id: ApplicationId,
) -> Result<CreatedApplication, Error> {
    let row = load(ctx, actor, id, Access::Write).await?;
    if !row.confidential {
        return Err(Error::NotFound);
    }
    let secret = ClientSecret::generate()?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::set_secret_hash(uow.tx(), id, &hash_secret(secret.expose()), now).await?;
    let uris = store::redirect_uris(uow.tx(), id).await?;
    uow.audit(NewEntry::new(kinds::APPLICATION_SECRET_ROTATED).detail("application_id", id.get()));
    uow.commit().await?;
    let mut application = info(row, uris)?;
    application.updated_at = now;
    Ok(CreatedApplication {
        application,
        secret: Some(secret),
    })
}

/// Deletes an application with every grant made for it: their tokens stop working at once.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn delete_application(ctx: &Ctx, actor: &Actor, id: ApplicationId) -> Result<(), Error> {
    load(ctx, actor, id, Access::Write).await?;
    let mut uow = ctx.write(actor).await?;
    store::delete_application(uow.tx(), id).await?;
    uow.audit(NewEntry::new(kinds::APPLICATION_DELETED).detail("application_id", id.get()));
    uow.commit().await?;
    tracing::debug!(application = %id, "OAuth application deleted");
    Ok(())
}
