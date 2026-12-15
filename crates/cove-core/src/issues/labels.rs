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
//! lose the link.
//!
//! **Organization labels (E10.21).** The labels of the organization that owns a repository (`org_labels.rs`)
//! are available in all its repositories: [`list_labels`] lists the repository's own labels and the
//! organization's, each marked with its [`LabelOrigin`]; they are put on issues like the repository's own
//! ([`add_issue_label`], [`remove_issue_label`]) and appear in [`list_issue_labels`], the filters and the
//! chips of the lists. The two kinds have their own ids; a [`LabelRef`] by id means a repository label,
//! `LabelRef::Organization` an organization label. **Name clashes**: both may exist (Gitea's behaviour,
//! the repository is free to name a label like the organization's). A name in a [`LabelRef`] finds the
//! repository's label first and the organization's label only when the repository has none of that name;
//! taking a label off by name takes whichever of the two is on the issue; filters by name match both.
//!
//! Who may do what is decided in `policy.rs`; a scan in `tests/issues_labels.rs` proves that every
//! public function of this file calls into the access check and the policy.

use cove_store::Timestamp;
use cove_store::ids::{IssueId, LabelId, RepoId, UserId};
use cove_store::issue_links::{self as links, NewRefEntry};
use cove_store::issues as issue_store;
use cove_store::labels::{self as store, LabelRow, LabelUpdate, NewLabel};
use cove_store::org_labels::{self as org_store, NewOrgLabelEntry, OrgLabelRow};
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
pub(super) const LABELS_LIST: &str = "labels";
/// The longest name of a label, in characters.
pub const LABEL_NAME_MAX_LEN: usize = 50;
/// The longest description of a label, in characters.
pub const LABEL_DESCRIPTION_MAX_LEN: usize = 200;

/// A label of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Label {
    /// The id, in the table of its [`origin`](Label::origin): a repository label and an organization label
    /// can have the same number.
    pub id: LabelId,
    /// Where the label is defined.
    pub origin: LabelOrigin,
    /// The repository the label belongs to (a repository label) or was listed for (an organization label
    /// listed or put on an issue of a repository, with the counts of that repository); `None` in the list
    /// of an organization.
    pub repository: Option<RepoId>,
    /// The organization of an organization label.
    pub organization: Option<UserId>,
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

/// Where a label is defined.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelOrigin {
    /// In the repository.
    Repository,
    /// In the organization that owns the repository (E10.21).
    Organization,
}

/// A label named by its id or its name (case-insensitive). In JSON a number (a repository label), a string
/// or `{"organization_label": 3}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum LabelRef {
    /// A repository label by id.
    Id(LabelId),
    /// By name: the repository's label, else the organization's.
    Name(String),
    /// An organization label by id.
    Organization {
        /// The id in the table of organization labels.
        organization_label: LabelId,
    },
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
pub(super) fn scope_of(name: &str) -> Option<&str> {
    name.rsplit_once('/')
        .filter(|(scope, item)| !scope.is_empty() && !item.is_empty())
        .map(|(scope, _)| scope)
}

pub(super) fn check_name(name: &str) -> Result<(), &'static str> {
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
pub(super) fn normalize_color(color: &str) -> Result<String, &'static str> {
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

pub(super) fn check_description(description: &str) -> Result<(), &'static str> {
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
        origin: LabelOrigin::Repository,
        repository: Some(row.repository_id),
        organization: None,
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

/// An organization label as a [`Label`]; `repository` is the repository it is shown for.
pub(super) fn org_label_from_row(row: OrgLabelRow, repository: Option<RepoId>) -> Label {
    Label {
        id: row.id,
        origin: LabelOrigin::Organization,
        repository,
        organization: Some(row.organization_id),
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

/// The label `label` names in `repo`, inside a command (`None`: there is none). Repository labels only:
/// what the management functions change.
async fn find_in_tx(uow: &mut UnitOfWork, repo: RepoId, label: &LabelRef) -> Result<Option<LabelRow>, Error> {
    Ok(match label {
        LabelRef::Id(id) => store::get(uow.tx(), repo, *id).await?,
        LabelRef::Name(name) => store::get_by_lower_name(uow.tx(), repo, &name.trim().to_lowercase()).await?,
        LabelRef::Organization { .. } => None,
    })
}

/// A label of either origin, as found for putting it on an issue.
enum Found {
    Repository(LabelRow),
    Organization(OrgLabelRow),
}

impl Found {
    fn name(&self) -> &str {
        match self {
            Self::Repository(label) => &label.name,
            Self::Organization(label) => &label.name,
        }
    }

    fn id(&self) -> LabelId {
        match self {
            Self::Repository(label) => label.id,
            Self::Organization(label) => label.id,
        }
    }

    fn is_exclusive(&self) -> bool {
        match self {
            Self::Repository(label) => label.is_exclusive,
            Self::Organization(label) => label.is_exclusive,
        }
    }

    fn origin(&self) -> LabelOrigin {
        match self {
            Self::Repository(_) => LabelOrigin::Repository,
            Self::Organization(_) => LabelOrigin::Organization,
        }
    }
}

/// The labels `label` can mean for an issue of `repo` (owned by `owner`), in the order they are tried: a
/// name finds the repository's label and then the organization's; an id the one of its table.
async fn candidates(
    uow: &mut UnitOfWork,
    repo: RepoId,
    owner: UserId,
    label: &LabelRef,
) -> Result<Vec<Found>, Error> {
    let mut found = Vec::new();
    match label {
        LabelRef::Id(id) => found.extend(store::get(uow.tx(), repo, *id).await?.map(Found::Repository)),
        LabelRef::Organization { organization_label } => found.extend(
            org_store::get(uow.tx(), owner, *organization_label)
                .await?
                .map(Found::Organization),
        ),
        LabelRef::Name(name) => {
            let lower = name.trim().to_lowercase();
            found.extend(
                store::get_by_lower_name(uow.tx(), repo, &lower)
                    .await?
                    .map(Found::Repository),
            );
            found.extend(
                org_store::get_by_lower_name(uow.tx(), owner, &lower)
                    .await?
                    .map(Found::Organization),
            );
        }
    }
    Ok(found)
}

/// The labels on an issue of `repo`, inside a command: the repository's and the organization's, ordered
/// by name (the repository's first for the same name).
async fn labels_on(uow: &mut UnitOfWork, issue: IssueId, repo: RepoId) -> Result<Vec<Label>, Error> {
    let mut labels: Vec<Label> = store::of_issue(uow.tx(), issue)
        .await?
        .into_iter()
        .map(label_from_row)
        .collect();
    labels.extend(
        org_store::of_issue(uow.tx(), issue)
            .await?
            .into_iter()
            .map(|row| org_label_from_row(row, Some(repo))),
    );
    labels.sort_by_key(|label| {
        (
            label.name.to_lowercase(),
            label.origin == LabelOrigin::Organization,
        )
    });
    Ok(labels)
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

/// The labels available in a repository ordered by name: its own and, when an organization owns it, the
/// organization's (the repository's first for the same name), one page at a time. Whoever may read the
/// issues unit. The counts of an organization label are those of this repository's issues.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_labels(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    page: PageRequest,
) -> Result<Page<Label>, Error> {
    let after: Option<(String, i64)> = page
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
    let repo_id = granted.row().id;
    let rows = org_store::list_combined(
        ctx.store().reader(),
        repo_id,
        Some(granted.row().owner_id),
        after.as_ref().map(|(name, origin)| (name.as_str(), *origin)),
        limit + 1,
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LABELS_LIST, &(row.lower_name.clone(), row.origin)),
        |row| combined_label(row, repo_id, granted.row().owner_id),
    ))
}

/// A row of the combined list as a [`Label`].
fn combined_label(row: org_store::CombinedRow, repo: RepoId, owner: UserId) -> Label {
    let organization = row.origin == 1;
    Label {
        id: row.id,
        origin: if organization {
            LabelOrigin::Organization
        } else {
            LabelOrigin::Repository
        },
        repository: Some(repo),
        organization: organization.then_some(owner),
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

/// A label available in a repository, repository or organization label (see the module documentation for
/// how a name is resolved). Whoever may read the issues unit.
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
    let owner = granted.row().owner_id;
    let reader = ctx.store().reader();
    let found = match &label {
        LabelRef::Id(id) => store::get(reader, repo, *id).await?.map(label_from_row),
        LabelRef::Organization { organization_label } => org_store::get(reader, owner, *organization_label)
            .await?
            .map(|row| org_label_from_row(row, Some(repo))),
        LabelRef::Name(name) => {
            let lower = name.trim().to_lowercase();
            match store::get_by_lower_name(reader, repo, &lower).await? {
                Some(row) => Some(label_from_row(row)),
                None => org_store::get_by_lower_name(reader, owner, &lower)
                    .await?
                    .map(|row| org_label_from_row(row, Some(repo))),
            }
        }
    };
    found.ok_or(Error::NotFound)
}

/// The labels on an issue ordered by name: the repository's and the organization's. Whoever may read the
/// issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_issue_labels(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Vec<Label>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let mut labels: Vec<Label> = store::of_issue(ctx.store().reader(), row.id)
        .await?
        .into_iter()
        .map(label_from_row)
        .collect();
    labels.extend(
        org_store::of_issue(ctx.store().reader(), row.id)
            .await?
            .into_iter()
            .map(|label| org_label_from_row(label, Some(row.repository_id))),
    );
    labels.sort_by_key(|label| {
        (
            label.name.to_lowercase(),
            label.origin == LabelOrigin::Organization,
        )
    });
    Ok(labels)
}

// ---------------------------------------------------------------------------------------------------
// Labels on issues

/// Puts a label (the repository's or the organization's) on an issue and returns the labels now on it.
/// Writers of the issues unit. An exclusive label takes the other exclusive labels of its scope off first,
/// of either origin (each with its own timeline entry); a label already on the issue changes nothing.
/// Records `label_added` and publishes [`Event::IssueLabelAdded`] (and [`Event::IssueLabelRemoved`] for each
/// label it displaced).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `label` (`unknown`: no such label in the repository or its organization).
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
    let label = candidates(&mut uow, row.repository_id, granted.row().owner_id, &label)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| Error::invalid("label", codes::UNKNOWN))?;
    let now = uow.now();
    let by = actor.user_id();
    let change = IssueChange::new(row.repository_id, row.id, row.number);
    if attach(&mut uow, row.id, &label, now).await? {
        if label.is_exclusive()
            && let Some(scope) = scope_of(label.name())
        {
            let on_issue = labels_on(&mut uow, row.id, row.repository_id).await?;
            for other in on_issue.iter().filter(|other| {
                !(other.origin == label.origin() && other.id == label.id())
                    && other.exclusive
                    && other.scope.as_deref() == Some(scope)
            }) {
                detach_by(&mut uow, row.id, other.origin, other.id).await?;
                record(
                    &mut uow,
                    row.id,
                    kinds::LABEL_REMOVED,
                    by,
                    other.origin,
                    other.id,
                    &other.name,
                    now,
                )
                .await?;
                uow.publish(Event::IssueLabelRemoved(label_event(
                    change.clone(),
                    other.origin,
                    other.id,
                )));
            }
        }
        record(
            &mut uow,
            row.id,
            kinds::LABEL_ADDED,
            by,
            label.origin(),
            label.id(),
            label.name(),
            now,
        )
        .await?;
        issue_store::touch(uow.tx(), row.id, 0, now).await?;
        uow.publish(Event::IssueLabelAdded(label_event(
            change,
            label.origin(),
            label.id(),
        )));
    }
    let labels = labels_on(&mut uow, row.id, row.repository_id).await?;
    uow.commit().await?;
    Ok(labels)
}

/// Takes a label off an issue and returns the labels now on it. Writers of the issues unit. A name takes
/// off whichever of the repository's and the organization's label of that name is on the issue (the
/// repository's first); a label that is not on the issue changes nothing. Records `label_removed` and
/// publishes [`Event::IssueLabelRemoved`].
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
    let candidates = candidates(&mut uow, row.repository_id, granted.row().owner_id, &label).await?;
    if candidates.is_empty() {
        return Err(Error::invalid("label", codes::UNKNOWN));
    }
    for label in candidates {
        if detach_by(&mut uow, row.id, label.origin(), label.id()).await? {
            let now = uow.now();
            record(
                &mut uow,
                row.id,
                kinds::LABEL_REMOVED,
                actor.user_id(),
                label.origin(),
                label.id(),
                label.name(),
                now,
            )
            .await?;
            issue_store::touch(uow.tx(), row.id, 0, now).await?;
            let change = IssueChange::new(row.repository_id, row.id, row.number);
            uow.publish(Event::IssueLabelRemoved(label_event(
                change,
                label.origin(),
                label.id(),
            )));
            break;
        }
    }
    let labels = labels_on(&mut uow, row.id, row.repository_id).await?;
    uow.commit().await?;
    Ok(labels)
}

fn label_event(change: IssueChange, origin: LabelOrigin, id: LabelId) -> IssueLabelChange {
    match origin {
        LabelOrigin::Repository => IssueLabelChange::new(change, id),
        LabelOrigin::Organization => IssueLabelChange::organization(change, id),
    }
}

/// Puts the label on the issue; `false` when it was on it already.
async fn attach(uow: &mut UnitOfWork, issue: IssueId, label: &Found, now: Timestamp) -> Result<bool, Error> {
    Ok(match label {
        Found::Repository(label) => store::attach(uow.tx(), issue, label.id, now).await?,
        Found::Organization(label) => org_store::attach(uow.tx(), issue, label.id, now).await?,
    })
}

/// Takes the label of `origin` off the issue; `false` when it was not on it.
async fn detach_by(
    uow: &mut UnitOfWork,
    issue: IssueId,
    origin: LabelOrigin,
    id: LabelId,
) -> Result<bool, Error> {
    Ok(match origin {
        LabelOrigin::Repository => store::detach(uow.tx(), issue, id).await?,
        LabelOrigin::Organization => org_store::detach(uow.tx(), issue, id).await?,
    })
}

/// Records a timeline entry about a label.
#[allow(clippy::too_many_arguments)]
async fn record(
    uow: &mut UnitOfWork,
    issue: IssueId,
    kind: &str,
    actor: Option<cove_store::ids::UserId>,
    origin: LabelOrigin,
    label: LabelId,
    name: &str,
    now: Timestamp,
) -> Result<(), Error> {
    match origin {
        LabelOrigin::Repository => {
            links::insert_ref_entry(
                uow.tx(),
                &NewRefEntry {
                    issue_id: issue,
                    kind,
                    actor_id: actor,
                    label_id: Some(label),
                    milestone_id: None,
                    subject_user_id: None,
                    name: Some(name),
                    now,
                },
            )
            .await?;
        }
        LabelOrigin::Organization => {
            org_store::insert_entry(
                uow.tx(),
                &NewOrgLabelEntry {
                    issue_id: issue,
                    kind,
                    actor_id: actor,
                    org_label_id: label,
                    name,
                    now,
                },
            )
            .await?;
        }
    }
    Ok(())
}
