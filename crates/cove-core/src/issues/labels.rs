//! Labels (E10.4): the labels of a repository (name, colour, description, an optional exclusive scope)
//! and putting them on issues.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`create_label`], [`update_label`], [`delete_label`], [`create_default_labels`] | manage the labels of a repository | writers of the issues unit |
//! | [`add_issue_label`], [`remove_issue_label`] | set labels on an issue (timeline entries `label_added`, `label_removed`) | writers of the unit (Gitea; not the author of the issue) |
//! | [`list_labels`], [`get_label`], [`list_issue_labels`] | read | whoever may read the unit |
//!
//! Names are unique per repository without regard to case. A name `scope/item` has the scope `scope`
//! (everything before the last `/`). A label may be **exclusive**, which needs a scope: putting it on an
//! issue takes the other exclusive labels of the same scope off, each with its own `label_removed` entry
//! (Gitea's exclusive labels). Renaming a label keeps it on its issues (they hold its id); the timeline
//! keeps the names as they were. Deleting a label takes it off every issue; its timeline entries stay and
//! lose the link. Organization-wide labels are not part of this milestone.
//!
//! Who may do what is decided in `policy.rs`; a scan in `tests/issues_labels.rs` proves that every
//! public function of this file calls into the access check and the policy.

use cove_store::Timestamp;
use cove_store::ids::{IssueId, LabelId, RepoId};
use cove_store::issue_links::{self as links, NewRefEntry};
use cove_store::issues as issue_store;
use cove_store::labels::{self as store, LabelRow, LabelUpdate, ListLabels, NewLabel};
use serde::{Deserialize, Serialize};

use super::{IssueRef, authorize_organize, kinds, load_issue, policy, read_issue};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, IssueChange, IssueLabelChange};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self};
use crate::repos::{RepoRef, Unit};
use crate::uow::UnitOfWork;
use cove_store::StoreError;

/// The list name inside the cursors of [`list_labels`].
const LABELS_LIST: &str = "labels";
/// The longest name of a label, in characters.
pub const LABEL_NAME_MAX_LEN: usize = 50;
/// The longest description of a label, in characters.
pub const LABEL_DESCRIPTION_MAX_LEN: usize = 200;

/// A label of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Label {
    /// The id.
    pub id: LabelId,
    /// The repository.
    pub repository: RepoId,
    /// The name as given.
    pub name: String,
    /// The scope of the name (`scope` of `scope/item`); `None` for a name without one.
    pub scope: Option<String>,
    /// The colour, `#rrggbb` in lowercase.
    pub color: String,
    /// The description; empty when not given.
    pub description: String,
    /// Exclusive within its scope (see the module documentation).
    pub exclusive: bool,
    /// The number of open issues (and pull requests) with the label.
    pub open_issues: u64,
    /// The number of closed issues (and pull requests) with the label.
    pub closed_issues: u64,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

/// A label of a repository named by its id or its name (case-insensitive). In JSON a number or a string.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum LabelRef {
    /// By id.
    Id(LabelId),
    /// By name.
    Name(String),
}

impl From<LabelId> for LabelRef {
    fn from(id: LabelId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for LabelRef {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

/// Input of [`create_label`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateLabel {
    /// The repository.
    pub repo: RepoRef,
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

/// Input of [`update_label`]: the fields to change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateLabel {
    /// The repository.
    pub repo: RepoRef,
    /// The label.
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

/// A label of the default set of [`create_default_labels`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultLabel {
    /// The name.
    pub name: &'static str,
    /// The colour.
    pub color: &'static str,
    /// The description.
    pub description: &'static str,
    /// Exclusive within its scope.
    pub exclusive: bool,
}

const DEFAULT_LABELS: [DefaultLabel; 9] = [
    DefaultLabel {
        name: "bug",
        color: "#d73a4a",
        description: "Something is not working",
        exclusive: false,
    },
    DefaultLabel {
        name: "enhancement",
        color: "#a2eeef",
        description: "A new feature or an improvement",
        exclusive: false,
    },
    DefaultLabel {
        name: "question",
        color: "#d876e3",
        description: "More information is needed",
        exclusive: false,
    },
    DefaultLabel {
        name: "documentation",
        color: "#0075ca",
        description: "Documentation needs work",
        exclusive: false,
    },
    DefaultLabel {
        name: "duplicate",
        color: "#cfd3d7",
        description: "This already exists",
        exclusive: false,
    },
    DefaultLabel {
        name: "invalid",
        color: "#e4e669",
        description: "This does not seem right",
        exclusive: false,
    },
    DefaultLabel {
        name: "wontfix",
        color: "#ffffff",
        description: "This will not be worked on",
        exclusive: false,
    },
    DefaultLabel {
        name: "help wanted",
        color: "#008672",
        description: "Extra attention is needed",
        exclusive: false,
    },
    DefaultLabel {
        name: "good first issue",
        color: "#7057ff",
        description: "Good for newcomers",
        exclusive: false,
    },
];

/// The default set of labels for a new repository, in the order [`create_default_labels`] creates them.
pub fn default_labels() -> &'static [DefaultLabel] {
    &DEFAULT_LABELS
}

// ---------------------------------------------------------------------------------------------------
// Validation and output

/// The scope of a name: everything before the last `/`, when both sides are not empty.
fn scope_of(name: &str) -> Option<&str> {
    name.rsplit_once('/')
        .filter(|(scope, item)| !scope.is_empty() && !item.is_empty())
        .map(|(scope, _)| scope)
}

fn check_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty() {
        Err(codes::REQUIRED)
    } else if name.chars().count() > LABEL_NAME_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if name.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// The colour as `#rrggbb` in lowercase, from `#rrggbb`, `rrggbb`, `#rgb` or `rgb`.
fn normalize_color(color: &str) -> Result<String, &'static str> {
    let digits = color.trim().trim_start_matches('#');
    if !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(codes::INVALID);
    }
    match digits.len() {
        6 => Ok(format!("#{}", digits.to_ascii_lowercase())),
        3 => {
            let mut full = String::from("#");
            for c in digits.chars() {
                full.push(c.to_ascii_lowercase());
                full.push(c.to_ascii_lowercase());
            }
            Ok(full)
        }
        _ => Err(codes::INVALID),
    }
}

fn check_description(description: &str) -> Result<(), &'static str> {
    if description.chars().count() > LABEL_DESCRIPTION_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if description.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn label_from_row(row: LabelRow) -> Label {
    Label {
        id: row.id,
        repository: row.repository_id,
        scope: scope_of(&row.name).map(str::to_owned),
        name: row.name,
        color: row.color,
        description: row.description,
        exclusive: row.is_exclusive,
        open_issues: u64::try_from(row.open_issues).unwrap_or(0),
        closed_issues: u64::try_from(row.closed_issues).unwrap_or(0),
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

/// The label `label` names in `repo`, inside a command (`None`: there is none).
async fn find_in_tx(uow: &mut UnitOfWork, repo: RepoId, label: &LabelRef) -> Result<Option<LabelRow>, Error> {
    Ok(match label {
        LabelRef::Id(id) => store::get(uow.tx(), repo, *id).await?,
        LabelRef::Name(name) => store::get_by_lower_name(uow.tx(), repo, &name.trim().to_lowercase()).await?,
    })
}

/// The labels on an issue, inside a command.
async fn labels_on(uow: &mut UnitOfWork, issue: IssueId) -> Result<Vec<Label>, Error> {
    Ok(store::of_issue(uow.tx(), issue)
        .await?
        .into_iter()
        .map(label_from_row)
        .collect())
}

// ---------------------------------------------------------------------------------------------------
// Managing labels

/// Creates a label in a repository. Writers of the issues unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`] and
/// [`codes::NAME_TAKEN`]; `Invalid` on `name` (`required`, `too_long`, `invalid`), `color` (`invalid`),
/// `description` (`too_long`, `invalid`) and `exclusive` (`invalid`: the name has no scope).
pub async fn create_label(ctx: &Ctx, actor: &Actor, input: CreateLabel) -> Result<Label, Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &input.repo).await?;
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
    v.finish()?;
    let color = color.map_err(|_| Error::Internal)?;
    let repo = granted.row().id;
    let now = uow.now();
    let lower = name.to_lowercase();
    let id = match store::insert(
        uow.tx(),
        &NewLabel {
            repository_id: repo,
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
    let row = store::get(uow.tx(), repo, id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(label_from_row(row))
}

/// Changes a label. Writers of the issues unit. The issues keep it; their timelines keep the old name.
///
/// Errors: as for [`create_label`]; `NotFound` also for a label that does not exist.
pub async fn update_label(ctx: &Ctx, actor: &Actor, input: UpdateLabel) -> Result<Label, Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let current = find_in_tx(&mut uow, repo, &input.label)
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
        return Ok(label_from_row(current));
    }
    let now = uow.now();
    let lower = name.to_lowercase();
    match store::update(
        uow.tx(),
        current.id,
        &LabelUpdate {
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
    let row = store::get(uow.tx(), repo, current.id)
        .await?
        .ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(label_from_row(row))
}

/// Deletes a label and takes it off every issue. Writers of the issues unit.
///
/// Errors: `NotFound` (also a label that does not exist), `Unauthenticated`, `Forbidden`; `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`].
pub async fn delete_label(ctx: &Ctx, actor: &Actor, repo: RepoRef, label: LabelRef) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &repo).await?;
    let found = find_in_tx(&mut uow, granted.row().id, &label)
        .await?
        .ok_or(Error::NotFound)?;
    store::delete(uow.tx(), found.id).await?;
    uow.commit().await?;
    Ok(())
}

/// Creates the labels of [`default_labels`] that the repository does not have yet (by name) and returns
/// the ones it created. Writers of the issues unit; meant for a new repository.
///
/// Errors: as for [`create_label`], without the field errors.
pub async fn create_default_labels(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<Vec<Label>, Error> {
    let mut uow = ctx.write(actor).await?;
    let granted = authorize_organize(&mut uow, ctx, actor, &repo).await?;
    let repo = granted.row().id;
    let now = uow.now();
    let mut created = Vec::new();
    for label in default_labels() {
        let lower = label.name.to_lowercase();
        if store::get_by_lower_name(uow.tx(), repo, &lower).await?.is_some() {
            continue;
        }
        let id = store::insert(
            uow.tx(),
            &NewLabel {
                repository_id: repo,
                name: label.name,
                lower_name: &lower,
                color: label.color,
                description: label.description,
                is_exclusive: label.exclusive,
                now,
            },
        )
        .await?;
        let row = store::get(uow.tx(), repo, id).await?.ok_or(Error::Internal)?;
        created.push(label_from_row(row));
    }
    uow.commit().await?;
    Ok(created)
}

// ---------------------------------------------------------------------------------------------------
// Reading

/// The labels of a repository ordered by name, one page at a time. Whoever may read the issues unit.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_labels(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<Label>, Error> {
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(LABELS_LIST))
        .transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(access::Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(
            access::Db::Reader(ctx.store()),
            row,
            access::Wanted::read(Unit::Issues),
        )
        .await?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        &ListLabels {
            repository_id: granted.row().id,
            after,
            limit: limit + 1,
        },
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LABELS_LIST, &row.name.to_lowercase()),
        label_from_row,
    ))
}

/// A label of a repository. Whoever may read the issues unit.
///
/// Errors: `NotFound` (also a label that does not exist), `Unauthenticated`, `Forbidden`.
pub async fn get_label(ctx: &Ctx, actor: &Actor, repo: RepoRef, label: LabelRef) -> Result<Label, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(access::Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(
            access::Db::Reader(ctx.store()),
            row,
            access::Wanted::read(Unit::Issues),
        )
        .await?;
    let repo = granted.row().id;
    let found = match &label {
        LabelRef::Id(id) => store::get(ctx.store().reader(), repo, *id).await?,
        LabelRef::Name(name) => {
            store::get_by_lower_name(ctx.store().reader(), repo, &name.trim().to_lowercase()).await?
        }
    };
    found.map(label_from_row).ok_or(Error::NotFound)
}

/// The labels on an issue ordered by name. Whoever may read the issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_issue_labels(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Vec<Label>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let rows = store::of_issue(ctx.store().reader(), row.id).await?;
    Ok(rows.into_iter().map(label_from_row).collect())
}

// ---------------------------------------------------------------------------------------------------
// Labels on issues

/// Puts a label on an issue and returns the labels now on it. Writers of the issues unit. An exclusive
/// label takes the other exclusive labels of its scope off first (each with its own timeline entry); a
/// label already on the issue changes nothing. Records `label_added` and publishes
/// [`Event::IssueLabelAdded`] (and [`Event::IssueLabelRemoved`] for each label it displaced).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `label` (`unknown`: no such label in the repository).
pub async fn add_issue_label(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    label: LabelRef,
) -> Result<Vec<Label>, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let label = find_in_tx(&mut uow, row.repository_id, &label)
        .await?
        .ok_or_else(|| Error::invalid("label", codes::UNKNOWN))?;
    let now = uow.now();
    let by = actor.user_id();
    let change = IssueChange::new(row.repository_id, row.id, row.number);
    if store::attach(uow.tx(), row.id, label.id, now).await? {
        if label.is_exclusive
            && let Some(scope) = scope_of(&label.name)
        {
            let on_issue = store::of_issue(uow.tx(), row.id).await?;
            for other in on_issue.iter().filter(|other| {
                other.id != label.id && other.is_exclusive && scope_of(&other.name) == Some(scope)
            }) {
                store::detach(uow.tx(), row.id, other.id).await?;
                record(&mut uow, row.id, kinds::LABEL_REMOVED, by, other, now).await?;
                uow.publish(Event::IssueLabelRemoved(IssueLabelChange::new(
                    change.clone(),
                    other.id,
                )));
            }
        }
        record(&mut uow, row.id, kinds::LABEL_ADDED, by, &label, now).await?;
        issue_store::touch(uow.tx(), row.id, 0, now).await?;
        uow.publish(Event::IssueLabelAdded(IssueLabelChange::new(change, label.id)));
    }
    let labels = labels_on(&mut uow, row.id).await?;
    uow.commit().await?;
    Ok(labels)
}

/// Takes a label off an issue and returns the labels now on it. Writers of the issues unit. A label that
/// is not on the issue changes nothing. Records `label_removed` and publishes
/// [`Event::IssueLabelRemoved`].
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `label` (`unknown`).
pub async fn remove_issue_label(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    label: LabelRef,
) -> Result<Vec<Label>, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::organize(actor, &granted, kind.unit())?;
    let label = find_in_tx(&mut uow, row.repository_id, &label)
        .await?
        .ok_or_else(|| Error::invalid("label", codes::UNKNOWN))?;
    if store::detach(uow.tx(), row.id, label.id).await? {
        let now = uow.now();
        record(
            &mut uow,
            row.id,
            kinds::LABEL_REMOVED,
            actor.user_id(),
            &label,
            now,
        )
        .await?;
        issue_store::touch(uow.tx(), row.id, 0, now).await?;
        let change = IssueChange::new(row.repository_id, row.id, row.number);
        uow.publish(Event::IssueLabelRemoved(IssueLabelChange::new(change, label.id)));
    }
    let labels = labels_on(&mut uow, row.id).await?;
    uow.commit().await?;
    Ok(labels)
}

/// Records a timeline entry about `label`.
async fn record(
    uow: &mut UnitOfWork,
    issue: IssueId,
    kind: &str,
    actor: Option<cove_store::ids::UserId>,
    label: &LabelRow,
    now: Timestamp,
) -> Result<(), Error> {
    links::insert_ref_entry(
        uow.tx(),
        &NewRefEntry {
            issue_id: issue,
            kind,
            actor_id: actor,
            label_id: Some(label.id),
            milestone_id: None,
            subject_user_id: None,
            name: Some(&label.name),
            now,
        },
    )
    .await?;
    Ok(())
}
