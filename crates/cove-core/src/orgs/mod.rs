//! Organizations (E05.10): owners of repositories besides users. Create, get, change, delete and list
//! them; searching is in [`crate::discovery::search_organizations`], repositories owned by an
//! organization are created by [`crate::repos::create_repository`] with the organization as owner.
//!
//! # The owner model
//!
//! An organization is a row of `users` with the kind `organization` (as in Gitea): users and
//! organizations share one namespace, kept by the database (a lowercase name is unique over both kinds,
//! reserved names are refused for both), and an organization's id is a [`UserId`]. Organizations never
//! sign in, hold tokens, become collaborators or appear in the user services (docs/dev/database.md).
//!
//! The creator is the first **owner**. Owners change and delete the organization and are admins of all
//! its repositories (`repos::access`): they are the members of its owners team. Teams, members and their
//! visibility are in [`crate::teams`]; a member is anyone in one of its teams.
//!
//! # Visibility
//!
//! [`OrgVisibility`] as Gitea's: `public` organizations are seen by everyone, `limited` ones by signed-in
//! users, `private` ones by their members, administrators and `System` only. An organization the actor
//! may not see answers `NotFound`, and so do its repositories, whatever their own visibility (except to
//! those with a grant: collaborators keep theirs).
//!
//! # Names and redirects
//!
//! A rename leaves the old name behind (`owner_redirects`, Gitea's `user_redirect`): the organization and
//! `old-name/repository` keep resolving, through the repository services too, until a user or an
//! organization takes the name.
//!
//! Who may do what is decided in `policy.rs`; the forms of the fields are in `rules.rs`.

pub(crate) mod policy;
pub(crate) mod rules;

use cove_store::Timestamp;
use cove_store::ids::UserId;
use cove_store::orgs::{self as store, ListOrgs, NewOrg, OrgRow, OrgUpdate};
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

pub use self::rules::{ORG_DESCRIPTION_MAX_LEN, ORG_WEBSITE_MAX_LEN};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, OrganizationCreated, OrganizationDeleted, OrganizationUpdated};
use crate::page::{Cursor, Page, PageRequest};
use crate::uow::UnitOfWork;
use crate::users::rules as user_rules;
use crate::users::{UserRef, UserState};

/// The list name inside the cursors of [`list_organizations`].
const ORGS_LIST: &str = "organizations";

/// Who sees an organization (and so its repositories), as Gitea's visibility of owners.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrgVisibility {
    /// Everyone who may see anything on the instance. The default.
    #[default]
    Public,
    /// Signed-in users; never anonymous visitors.
    Limited,
    /// Its members, administrators and `System` only.
    Private,
}

impl OrgVisibility {
    /// The stored form (`public`, `limited`, `private`).
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Limited => "limited",
            Self::Private => "private",
        }
    }

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "public" => Ok(Self::Public),
            "limited" => Ok(Self::Limited),
            "private" => Ok(Self::Private),
            other => {
                tracing::error!(visibility = other, "unknown owner visibility in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// An organization as the actor may see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Organization {
    /// The id (a user id: users and organizations share one table and namespace).
    pub id: UserId,
    /// The name, unique among users and organizations without regard to case.
    pub name: String,
    /// The display name (Gitea's full name); empty when not given.
    pub display_name: String,
    /// The description; empty when not given.
    pub description: String,
    /// The website (an http or https URL); empty when not given.
    pub website: String,
    /// Who sees it.
    pub visibility: OrgVisibility,
    /// The acting user owns it.
    pub is_owner: bool,
    /// When it was created.
    pub created_at: Timestamp,
    /// When its settings last changed.
    pub updated_at: Timestamp,
}

/// Which organization: by id or by name (without regard to case; an old name of a renamed organization
/// leads to it). In JSON a number or a string.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum OrgRef {
    /// By id.
    Id(UserId),
    /// By name.
    Name(String),
}

impl From<UserId> for OrgRef {
    fn from(id: UserId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for OrgRef {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

impl From<String> for OrgRef {
    fn from(name: String) -> Self {
        Self::Name(name)
    }
}

/// Input of [`create_organization`]. Build it with `..Default::default()` so new optional fields do not
/// break callers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CreateOrganization {
    /// The first owner: the acting user when `None` (`System` must name one). Only administrators and
    /// `System` name another user.
    #[serde(default)]
    pub owner: Option<UserRef>,
    /// The name, by the rules of user names (Gitea's): ASCII letters, digits, `-`, `_` and `.`, starting
    /// with a letter or digit, at most 40 characters, not reserved, not the name of a user or another
    /// organization.
    pub name: String,
    /// The display name, at most 100 characters; spaces around it are removed.
    #[serde(default)]
    pub display_name: Option<String>,
    /// The description, at most [`ORG_DESCRIPTION_MAX_LEN`] characters; spaces around it are removed.
    #[serde(default)]
    pub description: Option<String>,
    /// The website: an http or https URL of at most [`ORG_WEBSITE_MAX_LEN`] characters.
    #[serde(default)]
    pub website: Option<String>,
    /// Who sees it (default public).
    #[serde(default)]
    pub visibility: OrgVisibility,
}

/// Input of [`update_organization`]: fields left `None` stay as they are.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateOrganization {
    /// The organization to change.
    pub org: OrgRef,
    /// A new name; the old one leads to the organization and its repositories until it is taken.
    #[serde(default)]
    pub name: Option<String>,
    /// A new display name (empty removes it).
    #[serde(default)]
    pub display_name: Option<String>,
    /// A new description (empty removes it).
    #[serde(default)]
    pub description: Option<String>,
    /// A new website (empty removes it).
    #[serde(default)]
    pub website: Option<String>,
    /// A new visibility; its repositories follow at once.
    #[serde(default)]
    pub visibility: Option<OrgVisibility>,
}

impl UpdateOrganization {
    /// A change of `org` that changes nothing yet.
    pub fn of(org: impl Into<OrgRef>) -> Self {
        Self {
            org: org.into(),
            name: None,
            display_name: None,
            description: None,
            website: None,
            visibility: None,
        }
    }
}

/// Filter of [`list_organizations`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct OrganizationQuery {
    /// Only organizations whose name starts with this text (without regard to case).
    #[serde(default)]
    pub name_prefix: Option<String>,
    /// Only organizations the acting user belongs to (is in one of their teams).
    #[serde(default)]
    pub mine: bool,
}

/// Creates an organization; the acting user (or the named owner) is its first owner.
///
/// Errors: `Unauthenticated`, `Forbidden` (a user who is no administrator while the instance does not let
/// users create organizations, another owner than oneself without being an administrator, a token without
/// `write:organization` or read-only); `Invalid` on `owner` (`required` for `System`, `unknown`,
/// `disabled`), `name` (`required`, `too_long`, `invalid`, `reserved`), `display_name`, `description`,
/// `website` (`too_long`, `invalid`); `Conflict` with [`codes::NAME_TAKEN`] when a user or an
/// organization has the name. Publishes [`Event::OrganizationCreated`].
pub async fn create_organization(
    ctx: &Ctx,
    actor: &Actor,
    input: CreateOrganization,
) -> Result<Organization, Error> {
    // 1. Permission of the actor, before anything about the input is revealed.
    policy::write(actor)?;
    policy::create(actor, ctx.instance().users_may_create_organizations)?;

    // 2. Validation: every field, all errors at once.
    let display_name = input.display_name.as_deref().unwrap_or("").trim();
    let description = input.description.as_deref().unwrap_or("").trim();
    let website = input.website.as_deref().unwrap_or("").trim();
    let mut v = Validation::new();
    if input.owner.is_none() && actor.user_id().is_none() {
        v.check("owner", Err(codes::REQUIRED));
    }
    v.check("name", user_rules::check_name(&input.name));
    v.check("display_name", user_rules::check_display_name(display_name));
    v.check("description", rules::check_description(description));
    v.check("website", rules::check_website(website));
    v.finish()?;
    let lower_name = user_rules::lower_name(&input.name);

    // 3. One unit of work: the organization and its first owner.
    let mut uow = ctx.write(actor).await?;
    let owner = match &input.owner {
        Some(owner) => load_owner_user(&mut uow, owner).await?,
        None => actor.user_id().ok_or(Error::Internal)?,
    };
    policy::create_for(actor, owner)?;
    if user_store::name_taken(uow.tx(), &lower_name, None).await? {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    // The name is taken back from a renamed owner that left it behind. Ported from Gitea (MIT),
    // models/organization/org.go (`CreateOrganization`: `DeleteUserRedirect`), see THIRD-PARTY-NOTICES.md.
    store::delete_owner_redirect(uow.tx(), &lower_name).await?;
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &NewOrg {
            name: &input.name,
            lower_name: &lower_name,
            display_name,
            description,
            website,
            visibility: input.visibility.as_db(),
            now,
        },
    )
    .await?;
    store::add_owner(uow.tx(), id, owner, now).await?;
    uow.publish(Event::OrganizationCreated(OrganizationCreated::new(
        id,
        &input.name,
        owner,
        input.visibility,
    )));
    uow.commit().await?;

    // 4. Typed output, as this actor may see it.
    Ok(Organization {
        id,
        name: input.name,
        display_name: display_name.to_owned(),
        description: description.to_owned(),
        website: website.to_owned(),
        visibility: input.visibility,
        is_owner: actor.user_id() == Some(owner),
        created_at: now,
        updated_at: now,
    })
}

/// An organization by id or by name (without regard to case; an old name of a renamed organization leads
/// to it, and the output has the current name).
///
/// Errors: `NotFound` (also for an organization the actor may not see), `Unauthenticated` (an anonymous
/// actor when the instance requires signing in), `Forbidden` (a token without `read:organization`).
pub async fn get_organization(ctx: &Ctx, actor: &Actor, org: OrgRef) -> Result<Organization, Error> {
    policy::read(actor, ctx.instance().require_sign_in)?;
    let viewer = policy::viewer(actor);
    let row = match &org {
        OrgRef::Id(id) => store::get(ctx.store().reader(), *id, viewer).await?,
        OrgRef::Name(name) => {
            store::get_by_lower_name(ctx.store().reader(), &user_rules::lower_name(name), viewer).await?
        }
    };
    visible(actor, row)
}

/// Lists the organizations the actor may see, ordered by name (without regard to case); one page at a
/// time.
///
/// Errors: `Unauthenticated` (an anonymous actor when the instance requires signing in, or asking for
/// `mine`), `Forbidden` (a token without `read:organization`); `Invalid` on `cursor`.
pub async fn list_organizations(
    ctx: &Ctx,
    actor: &Actor,
    query: OrganizationQuery,
    page: PageRequest,
) -> Result<Page<Organization>, Error> {
    policy::read(actor, ctx.instance().require_sign_in)?;
    if query.mine && matches!(actor, Actor::Anonymous) {
        return Err(Error::Unauthenticated);
    }
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(ORGS_LIST))
        .transpose()?;
    let prefix = query.name_prefix.as_deref().map(user_rules::lower_name);
    let limit = page.limit();
    let viewer = policy::viewer(actor);
    if query.mine && viewer.is_none() {
        // `System` belongs to no organization.
        return Ok(Page {
            items: Vec::new(),
            next_cursor: None,
        });
    }
    let rows = store::list(
        ctx.store().reader(),
        &ListOrgs {
            visible: policy::listing(actor),
            viewer,
            member: viewer.filter(|_| query.mine),
            public_membership_only: false,
            lower_name_prefix: prefix.as_deref(),
            after: after.as_deref(),
            limit: limit + 1,
        },
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|row| Ok((row.lower_name.clone(), output(row)?)))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(ORGS_LIST, key),
        |(_, item)| item,
    ))
}

/// The organizations a user belongs to that the actor may see, ordered by name; one page at a time. The
/// user themself and administrators see every membership, others the public ones.
///
/// Errors: `NotFound` (no such user), `Unauthenticated` (an anonymous actor when the instance requires
/// signing in), `Forbidden` (a token without `read:organization`); `Invalid` on `cursor`.
pub async fn list_organizations_of(
    ctx: &Ctx,
    actor: &Actor,
    user: UserRef,
    page: PageRequest,
) -> Result<Page<Organization>, Error> {
    policy::read(actor, ctx.instance().require_sign_in)?;
    let target = crate::users::get_user(ctx, actor, user).await?.id;
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(ORGS_LIST))
        .transpose()?;
    let limit = page.limit();
    let viewer = policy::viewer(actor);
    let sees_all = viewer == Some(target)
        || matches!(actor, Actor::System)
        || matches!(actor, Actor::User(u) if u.is_admin())
        || matches!(actor, Actor::Token(t) if t.is_admin());
    let rows = store::list(
        ctx.store().reader(),
        &ListOrgs {
            visible: policy::listing(actor),
            viewer,
            member: Some(target),
            public_membership_only: !sees_all,
            lower_name_prefix: None,
            after: after.as_deref(),
            limit: limit + 1,
        },
    )
    .await?;
    let items = rows
        .into_iter()
        .map(|row| Ok((row.lower_name.clone(), output(row)?)))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(ORGS_LIST, key),
        |(_, item)| item,
    ))
}

/// Changes an organization's name, display name, description, website or visibility. Its owners,
/// administrators and `System`. A rename leaves the old name as a redirect (see "Names and redirects" in
/// the module documentation); a change of visibility applies to its repositories at once.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden` (not an owner, a token without
/// `write:organization`); `Invalid` on `name`, `display_name`, `description`, `website`; `Conflict` with
/// [`codes::NAME_TAKEN`]. Publishes [`Event::OrganizationUpdated`] when something changed.
pub async fn update_organization(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateOrganization,
) -> Result<Organization, Error> {
    policy::write(actor)?;
    let display_name = input.display_name.as_deref().map(str::trim);
    let description = input.description.as_deref().map(str::trim);
    let website = input.website.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(name) = &input.name {
        v.check("name", user_rules::check_name(name));
    }
    if let Some(display_name) = display_name {
        v.check("display_name", user_rules::check_display_name(display_name));
    }
    if let Some(description) = description {
        v.check("description", rules::check_description(description));
    }
    if let Some(website) = website {
        v.check("website", rules::check_website(website));
    }

    let mut uow = ctx.write(actor).await?;
    let old = load_managed(&mut uow, actor, &input.org).await?;
    v.finish()?;

    let mut new = old.clone();
    let mut changed = Vec::new();
    if let Some(name) = input.name.filter(|name| *name != old.name) {
        let lower_name = user_rules::lower_name(&name);
        if user_store::name_taken(uow.tx(), &lower_name, Some(old.id)).await? {
            return Err(Error::conflict(codes::NAME_TAKEN));
        }
        new.name = name;
        new.lower_name = lower_name;
        changed.push("name");
    }
    if let Some(display_name) = display_name.filter(|d| *d != old.display_name) {
        new.display_name = display_name.to_owned();
        changed.push("display_name");
    }
    if let Some(description) = description.filter(|d| *d != old.description) {
        new.description = description.to_owned();
        changed.push("description");
    }
    if let Some(website) = website.filter(|w| *w != old.website) {
        new.website = website.to_owned();
        changed.push("website");
    }
    if let Some(visibility) = input.visibility.filter(|v| v.as_db() != old.visibility) {
        new.visibility = visibility.as_db().to_owned();
        changed.push("visibility");
    }
    if changed.is_empty() {
        return output(old);
    }
    new.updated_at = uow.now();
    if new.lower_name != old.lower_name {
        // The new name is this organization's now; the old one leads to it. Ported from Gitea (MIT),
        // models/user/redirect.go (`NewUserRedirect`) and services/user/user.go (`RenameUser`), see
        // THIRD-PARTY-NOTICES.md. A change of case only leaves nothing behind.
        store::delete_owner_redirect(uow.tx(), &new.lower_name).await?;
        store::add_owner_redirect(uow.tx(), &old.lower_name, old.id, new.updated_at).await?;
    }
    store::update(
        uow.tx(),
        old.id,
        &OrgUpdate {
            name: &new.name,
            lower_name: &new.lower_name,
            display_name: &new.display_name,
            description: &new.description,
            website: &new.website,
            visibility: &new.visibility,
            now: new.updated_at,
        },
    )
    .await?;
    let previous_name = (new.name != old.name).then(|| old.name.clone());
    uow.publish(Event::OrganizationUpdated(OrganizationUpdated::new(
        old.id,
        &new.name,
        previous_name,
        changed,
    )));
    uow.commit().await?;
    output(new)
}

/// Deletes an organization that owns no repository (transfer or delete them first), with its owners, its
/// old names and the pending transfers to it. Its owners, administrators and `System`.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Conflict` with [`codes::HAS_REPOSITORIES`].
/// Publishes [`Event::OrganizationDeleted`].
pub async fn delete_organization(ctx: &Ctx, actor: &Actor, org: OrgRef) -> Result<(), Error> {
    policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let row = load_managed(&mut uow, actor, &org).await?;
    if store::has_repositories(uow.tx(), row.id).await? {
        return Err(Error::conflict(codes::HAS_REPOSITORIES));
    }
    store::delete(uow.tx(), row.id).await?;
    uow.publish(Event::OrganizationDeleted(OrganizationDeleted::new(
        row.id, &row.name,
    )));
    uow.commit().await?;
    Ok(())
}

/// The organization `org` names, inside a command's transaction, if the actor sees it and may change it.
///
/// Errors: `NotFound` (none, or not seen), `Forbidden` (seen, not an owner).
pub(crate) async fn load_managed(uow: &mut UnitOfWork, actor: &Actor, org: &OrgRef) -> Result<OrgRow, Error> {
    let viewer = policy::viewer(actor);
    let row = match org {
        OrgRef::Id(id) => store::get(uow.tx(), *id, viewer).await?,
        OrgRef::Name(name) => {
            store::get_by_lower_name(uow.tx(), &user_rules::lower_name(name), viewer).await?
        }
    };
    let row = row.ok_or(Error::NotFound)?;
    let visibility = OrgVisibility::from_db(&row.visibility)?;
    if !policy::sees(actor, visibility, row.viewer_member || row.viewer_owner) {
        return Err(Error::NotFound);
    }
    policy::manage(actor, row.viewer_owner)?;
    Ok(row)
}

/// The id of an organization the actor may manage (its owners, administrators, `System`), read without a
/// transaction.
///
/// Errors: `Unauthenticated`, `NotFound` (none, or not seen), `Forbidden` (seen, not an owner).
pub(crate) async fn managed_org_id(ctx: &Ctx, actor: &Actor, org: &OrgRef) -> Result<UserId, Error> {
    policy::write(actor)?;
    let viewer = policy::viewer(actor);
    let row = match org {
        OrgRef::Id(id) => store::get(ctx.store().reader(), *id, viewer).await?,
        OrgRef::Name(name) => {
            store::get_by_lower_name(ctx.store().reader(), &user_rules::lower_name(name), viewer).await?
        }
    };
    let row = row.ok_or(Error::NotFound)?;
    let visibility = OrgVisibility::from_db(&row.visibility)?;
    if !policy::sees(actor, visibility, row.viewer_member || row.viewer_owner) {
        return Err(Error::NotFound);
    }
    policy::manage(actor, row.viewer_owner)?;
    Ok(row.id)
}

/// The first owner of a new organization: an active user (never an organization).
async fn load_owner_user(uow: &mut UnitOfWork, owner: &UserRef) -> Result<UserId, Error> {
    let row = match owner {
        UserRef::Id(id) => user_store::get(uow.tx(), *id).await?,
        UserRef::Name(name) => user_store::get_by_lower_name(uow.tx(), &user_rules::lower_name(name)).await?,
    };
    let row = row.ok_or_else(|| Error::invalid("owner", codes::UNKNOWN))?;
    if UserState::from_db(&row.state)? == UserState::Disabled {
        return Err(Error::invalid("owner", codes::DISABLED));
    }
    Ok(row.id)
}

/// `row` if the actor sees it, else `NotFound`.
fn visible(actor: &Actor, row: Option<OrgRow>) -> Result<Organization, Error> {
    let row = row.ok_or(Error::NotFound)?;
    let visibility = OrgVisibility::from_db(&row.visibility)?;
    if !policy::sees(actor, visibility, row.viewer_member || row.viewer_owner) {
        return Err(Error::NotFound);
    }
    output(row)
}

/// The output of an organization the actor may see.
pub(crate) fn output(row: OrgRow) -> Result<Organization, Error> {
    Ok(Organization {
        id: row.id,
        visibility: OrgVisibility::from_db(&row.visibility)?,
        name: row.name,
        display_name: row.display_name,
        description: row.description,
        website: row.website,
        is_owner: row.viewer_owner,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}
