//! Organization-level labels (E10.21): labels an organization defines once and every repository it owns
//! can put on its issues. Their assignment to issues lives with the repository labels
//! (`add_issue_label` and friends, see `labels.rs`); this module manages the labels themselves.
//!
//! | Action | Allowed to |
//! |---|---|
//! | List and read the labels of an organization | whoever may see the organization |
//! | Create, change, delete | the owners of the organization, administrators, `System`; a token needs `write:organization` |
//!
//! Names are unique per organization without regard to case. The same name may exist as a repository label
//! (Gitea's behaviour); see the module documentation of `labels.rs` for how a name resolves. Deleting a label
//! takes it off every issue; timeline entries keep its name.

use cove_store::StoreError;
use cove_store::org_labels::{self as store, NewOrgLabel, OrgLabelUpdate};
use serde::Deserialize;

use super::labels::{Label, check_description, check_name, normalize_color, org_label_from_row, scope_of};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, OrganizationLabelChange};
use crate::orgs::{self, OrgRef, load_managed, policy};
use crate::page::Cursor;
use crate::page::{Page, PageRequest};

use super::labels::LabelRef;

const ORG_LABELS_LIST: &str = "org_labels";

/// Input of [`create_org_label`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateOrgLabel {
    /// The organization.
    pub org: OrgRef,
    /// The name: 1 to 50 characters after trimming, no control characters.
    pub name: String,
    /// The colour: `#rrggbb` or `#rgb` (the `#` may be left out).
    pub color: String,
    /// The description: at most 200 characters.
    #[serde(default)]
    pub description: String,
    /// Exclusive within its scope; the name needs a scope (`scope/item`).
    #[serde(default)]
    pub exclusive: bool,
}

/// Input of [`update_org_label`]: the fields to change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateOrgLabel {
    /// The organization.
    pub org: OrgRef,
    /// The label: its id or its name.
    pub label: LabelRef,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// A new colour.
    #[serde(default)]
    pub color: Option<String>,
    /// A new description (empty removes it).
    #[serde(default)]
    pub description: Option<String>,
    /// Exclusive or not.
    #[serde(default)]
    pub exclusive: Option<bool>,
}

fn lookup_name(label: &LabelRef) -> Option<String> {
    match label {
        LabelRef::Name(name) => Some(name.trim().to_lowercase()),
        _ => None,
    }
}

async fn find(
    uow: &mut crate::uow::UnitOfWork,
    organization: cove_store::ids::UserId,
    label: &LabelRef,
) -> Result<Option<store::OrgLabelRow>, Error> {
    Ok(match (label, lookup_name(label)) {
        (_, Some(lower)) => store::get_by_lower_name(uow.tx(), organization, &lower).await?,
        (LabelRef::Id(id), _) => store::get(uow.tx(), organization, *id).await?,
        (LabelRef::Organization { organization_label }, _) => {
            store::get(uow.tx(), organization, *organization_label).await?
        }
        _ => None,
    })
}

/// The labels of an organization ordered by name, one page at a time. Whoever may see the organization.
///
/// Errors: `NotFound` (also an organization the actor may not see), `Unauthenticated`, `Forbidden`;
/// `Invalid` on `cursor`.
pub async fn list_org_labels(
    ctx: &Ctx,
    actor: &Actor,
    org: OrgRef,
    page: PageRequest,
) -> Result<Page<Label>, Error> {
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(ORG_LABELS_LIST))
        .transpose()?;
    let organization = orgs::get_organization(ctx, actor, org).await?;
    let limit = page.limit();
    let rows = store::list(ctx.store().reader(), organization.id, after.as_deref(), limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(ORG_LABELS_LIST, &row.name.to_lowercase()),
        |row| org_label_from_row(row, None),
    ))
}

/// One label of an organization, by id or name. Whoever may see the organization.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_org_label(ctx: &Ctx, actor: &Actor, org: OrgRef, label: LabelRef) -> Result<Label, Error> {
    let organization = orgs::get_organization(ctx, actor, org).await?;
    let reader = ctx.store().reader();
    let row = match (&label, lookup_name(&label)) {
        (_, Some(lower)) => store::get_by_lower_name(reader, organization.id, &lower).await?,
        (LabelRef::Id(id), _) => store::get(reader, organization.id, *id).await?,
        (LabelRef::Organization { organization_label }, _) => {
            store::get(reader, organization.id, *organization_label).await?
        }
        _ => None,
    };
    Ok(org_label_from_row(row.ok_or(Error::NotFound)?, None))
}

/// Creates a label for an organization. Owners of the organization.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `name`, `color`, `description`,
/// `exclusive`; `Conflict` [`codes::NAME_TAKEN`]. Publishes [`Event::OrganizationLabelCreated`].
pub async fn create_org_label(ctx: &Ctx, actor: &Actor, input: CreateOrgLabel) -> Result<Label, Error> {
    policy::write(actor)?;
    let name = input.name.trim();
    let description = input.description.trim();
    let mut v = Validation::new();
    v.check("name", check_name(name));
    let color = normalize_color(&input.color);
    v.check("color", color.as_ref().map(|_| ()).map_err(|code| *code));
    v.check("description", check_description(description));
    if input.exclusive && scope_of(name).is_none() {
        v.check("exclusive", Err(codes::INVALID));
    }
    let mut uow = ctx.write(actor).await?;
    let org = load_managed(&mut uow, actor, &input.org).await?;
    v.finish()?;
    let color = color.map_err(|_| Error::Internal)?;
    let now = uow.now();
    let lower = name.to_lowercase();
    let id = match store::insert(
        uow.tx(),
        &NewOrgLabel {
            organization_id: org.id,
            name,
            lower_name: &lower,
            color: &color,
            description,
            is_exclusive: input.exclusive,
            now,
        },
    )
    .await
    {
        Ok(id) => id,
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::NAME_TAKEN)),
        Err(error) => return Err(error.into()),
    };
    let row = store::get(uow.tx(), org.id, id).await?.ok_or(Error::Internal)?;
    uow.publish(Event::OrganizationLabelCreated(OrganizationLabelChange::new(
        org.id, id,
    )));
    uow.commit().await?;
    Ok(org_label_from_row(row, None))
}

/// Changes a label of an organization. Owners of the organization. The issues keep it; their timelines keep
/// the old name.
///
/// Errors: as for [`create_org_label`]; `NotFound` also for a label that does not exist. Publishes
/// [`Event::OrganizationLabelUpdated`] when something changed.
pub async fn update_org_label(ctx: &Ctx, actor: &Actor, input: UpdateOrgLabel) -> Result<Label, Error> {
    policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let org = load_managed(&mut uow, actor, &input.org).await?;
    let current = find(&mut uow, org.id, &input.label)
        .await?
        .ok_or(Error::NotFound)?;
    let name = input.name.as_deref().map_or(current.name.as_str(), str::trim);
    let description = input
        .description
        .as_deref()
        .map_or(current.description.as_str(), str::trim);
    let exclusive = input.exclusive.unwrap_or(current.is_exclusive);
    let color = match &input.color {
        Some(color) => normalize_color(color),
        None => Ok(current.color.clone()),
    };
    let mut v = Validation::new();
    v.check("name", check_name(name));
    v.check("color", color.as_ref().map(|_| ()).map_err(|code| *code));
    v.check("description", check_description(description));
    if exclusive && scope_of(name).is_none() {
        v.check("exclusive", Err(codes::INVALID));
    }
    v.finish()?;
    let color = color.map_err(|_| Error::Internal)?;
    if (name, color.as_str(), description, exclusive)
        == (
            current.name.as_str(),
            current.color.as_str(),
            current.description.as_str(),
            current.is_exclusive,
        )
    {
        return Ok(org_label_from_row(current, None));
    }
    let now = uow.now();
    let lower = name.to_lowercase();
    match store::update(
        uow.tx(),
        current.id,
        &OrgLabelUpdate {
            name,
            lower_name: &lower,
            color: &color,
            description,
            is_exclusive: exclusive,
            now,
        },
    )
    .await
    {
        Ok(()) => {}
        Err(StoreError::Conflict { .. }) => return Err(Error::conflict(codes::NAME_TAKEN)),
        Err(error) => return Err(error.into()),
    }
    let row = store::get(uow.tx(), org.id, current.id)
        .await?
        .ok_or(Error::Internal)?;
    uow.publish(Event::OrganizationLabelUpdated(OrganizationLabelChange::new(
        org.id, current.id,
    )));
    uow.commit().await?;
    Ok(org_label_from_row(row, None))
}

/// Deletes a label of an organization and takes it off every issue. Owners of the organization.
///
/// Errors: `NotFound` (also a label that does not exist), `Unauthenticated`, `Forbidden`. Publishes
/// [`Event::OrganizationLabelDeleted`].
pub async fn delete_org_label(ctx: &Ctx, actor: &Actor, org: OrgRef, label: LabelRef) -> Result<(), Error> {
    policy::write(actor)?;
    let mut uow = ctx.write(actor).await?;
    let org = load_managed(&mut uow, actor, &org).await?;
    let found = find(&mut uow, org.id, &label).await?.ok_or(Error::NotFound)?;
    store::delete(uow.tx(), found.id).await?;
    uow.publish(Event::OrganizationLabelDeleted(OrganizationLabelChange::new(
        org.id, found.id,
    )));
    uow.commit().await?;
    Ok(())
}
