//! Discovery (E05.8): searching repositories and users by name and description.
//!
//! | Search | Matches | Shows |
//! |---|---|---|
//! | [`search_repositories`] | the name or the description contains the text | exactly the repositories the actor may read: the list filter of the access check (`repos::access::listing`), the SQL twin of its one decision |
//! | [`search_users`] | the name or the display name contains the text; administrators also match the e-mail address | active users (never organizations); administrators and `System` also see disabled ones |
//! | [`search_organizations`] | the name or the display name contains the text | the organizations the actor may see (`orgs::policy`: public ones, limited ones to signed-in users, private ones to their members) |
//!
//! The text is trimmed and matched as a substring, without regard to case for ASCII letters (SQLite
//! `LIKE`; the characters `%`, `_` and `\` in it are literal). No text matches everything. Each search
//! is one query on the reader, however many rows exist: the sorts are served by indexes
//! (`0010_discovery.sql`), so a page costs the page, not the table.
//!
//! The instance setting `discovery_requires_sign_in` ([`crate::instance`]) refuses anonymous actors with
//! `Unauthenticated`; `require_sign_in` does so for repositories already.
//!
//! # Order and cursors
//!
//! [`Sort::Name`] (default, ascending), [`Sort::Updated`] and [`Sort::Created`] (default newest first),
//! [`Sort::Stars`] (repositories only, most starred first),
//! ascending or descending ([`SortOrder`]). The cursor holds the sort, the order, the key of the last item
//! and its id; the next page starts after exactly that `(key, id)`, so it is stable while items are added
//! or changed. A cursor of another sort or order, or of another list, is `Invalid` on `cursor`. The text
//! is not part of the cursor: keep it the same while paging.

use cove_store::Timestamp;
use cove_store::discovery::{self as store, Key, SearchOrgs, SearchRepos, SearchUsers};
use cove_store::ids::RepoId;
use cove_store::repos::RepoRow;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::orgs::{self, Organization, policy as org_policy};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{self, Repository};
use crate::users::{UserSummary, policy, summary_from_row};

const REPOS_SEARCH: &str = "search_repositories";
const USERS_SEARCH: &str = "search_users";
const ORGS_SEARCH: &str = "search_organizations";

/// The longest search text, in characters.
pub const TEXT_MAX_LEN: usize = 100;

/// What a search is ordered by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    /// By name, without regard to case.
    #[default]
    Name,
    /// By the time of the last change.
    Updated,
    /// By creation time.
    Created,
    /// By the number of stars (repositories only; users and organizations refuse it with `Invalid` on
    /// `sort`).
    Stars,
}

/// The direction of a sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    /// Smallest key first (A to Z, oldest first).
    Asc,
    /// Largest key first (Z to A, newest first).
    Desc,
}

impl Sort {
    /// The direction when none is asked for: names ascending, times newest first.
    fn natural_order(self) -> SortOrder {
        match self {
            Sort::Name => SortOrder::Asc,
            Sort::Updated | Sort::Created | Sort::Stars => SortOrder::Desc,
        }
    }

    fn to_store(self) -> store::Sort {
        match self {
            Sort::Name => store::Sort::Name,
            Sort::Updated => store::Sort::Updated,
            Sort::Created => store::Sort::Created,
            Sort::Stars => store::Sort::Stars,
        }
    }
}

/// Input of [`search_repositories`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct RepositorySearch {
    /// Text the name or the description contains; none or empty: every repository the actor may see.
    #[serde(default)]
    pub text: Option<String>,
    /// Only repositories of this user (name, without regard to case).
    #[serde(default)]
    pub owner: Option<String>,
    /// Only repositories with this topic (E17.7).
    #[serde(default)]
    pub topic: Option<String>,
    /// The sort; by name when not given.
    #[serde(default)]
    pub sort: Sort,
    /// The direction; ascending for names, newest first for times when not given.
    #[serde(default)]
    pub order: Option<SortOrder>,
}

/// Input of [`search_users`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UserSearch {
    /// Text the name or the display name contains (administrators: or the e-mail address); none or
    /// empty: every user the actor may see.
    #[serde(default)]
    pub text: Option<String>,
    /// The sort; by name when not given.
    #[serde(default)]
    pub sort: Sort,
    /// The direction; ascending for names, newest first for times when not given.
    #[serde(default)]
    pub order: Option<SortOrder>,
}

/// Input of [`search_organizations`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct OrganizationSearch {
    /// Text the name or the display name contains; none or empty: every organization the actor may see.
    #[serde(default)]
    pub text: Option<String>,
    /// The sort; by name when not given.
    #[serde(default)]
    pub sort: Sort,
    /// The direction; ascending for names, newest first for times when not given.
    #[serde(default)]
    pub order: Option<SortOrder>,
}

/// The key of the last item of a page.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum CursorKey {
    Name(String),
    Time(i64),
    Count(i64),
}

/// What a cursor of a search holds.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Position {
    sort: Sort,
    order: SortOrder,
    key: CursorKey,
    id: i64,
}

impl Position {
    fn new(sort: Sort, order: SortOrder, name: &str, time: Timestamp, count: i64, id: i64) -> Self {
        let key = match sort {
            Sort::Name => CursorKey::Name(name.to_owned()),
            Sort::Updated | Sort::Created => CursorKey::Time(time.as_unix_millis()),
            Sort::Stars => CursorKey::Count(count),
        };
        Self { sort, order, key, id }
    }

    /// The store's position, after checking that the cursor belongs to this sort and order.
    fn after(&self, sort: Sort, order: SortOrder) -> Result<store::After<'_>, Error> {
        let key = match (&self.key, sort) {
            (CursorKey::Name(name), Sort::Name) => Key::Text(name),
            (CursorKey::Time(millis), Sort::Updated | Sort::Created) => {
                Key::Time(Timestamp::from_unix_millis(*millis))
            }
            (CursorKey::Count(count), Sort::Stars) => Key::Count(*count),
            _ => return Err(Error::invalid("cursor", codes::INVALID)),
        };
        if self.sort != sort || self.order != order {
            return Err(Error::invalid("cursor", codes::INVALID));
        }
        Ok((key, self.id))
    }
}

/// The trimmed lowercase text, `None` when empty. `Invalid` on `text` when it is longer than
/// [`TEXT_MAX_LEN`].
fn needle(text: Option<&str>) -> Result<Option<String>, Error> {
    let text = text.map(str::trim).unwrap_or_default();
    if text.chars().count() > TEXT_MAX_LEN {
        return Err(Error::invalid("text", codes::TOO_LONG));
    }
    Ok((!text.is_empty()).then(|| text.to_ascii_lowercase()))
}

/// Users and organizations have no stars to sort by.
fn no_stars(sort: Sort) -> Result<(), Error> {
    if sort == Sort::Stars {
        return Err(Error::invalid("sort", codes::INVALID));
    }
    Ok(())
}

/// Anonymous actors on an instance that hides discovery from them.
pub(crate) fn gate(ctx: &Ctx, actor: &Actor) -> Result<(), Error> {
    if ctx.instance().discovery_requires_sign_in && matches!(actor, Actor::Anonymous) {
        return Err(Error::Unauthenticated);
    }
    Ok(())
}

/// Searches repositories by name and description, showing exactly those the actor may read.
///
/// Errors: `Unauthenticated` (an anonymous actor when the instance requires signing in, or hides
/// discovery), `Forbidden` (a token without `read:repository`); `Invalid` on `text` (`too_long`) or
/// `cursor`.
pub async fn search_repositories(
    ctx: &Ctx,
    actor: &Actor,
    query: RepositorySearch,
    page: PageRequest,
) -> Result<Page<Repository>, Error> {
    gate(ctx, actor)?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let listing = resolver.listing()?;
    let text = needle(query.text.as_deref())?;
    let order = query.order.unwrap_or_else(|| query.sort.natural_order());
    let position: Option<Position> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(REPOS_SEARCH))
        .transpose()?;
    let after = position
        .as_ref()
        .map(|position| position.after(query.sort, order))
        .transpose()?;
    let owner = query.owner.as_deref().map(str::to_ascii_lowercase);
    let topic = query.topic.as_deref().map(|t| t.trim().to_lowercase());
    let limit = page.limit();

    let rows = store::search_repos(
        ctx.store().reader(),
        &SearchRepos {
            visible: listing.visible,
            only: listing.only.as_deref(),
            viewer: resolver.viewer(),
            owner_lower_name: owner.as_deref(),
            visibility: None,
            text: text.as_deref(),
            topic: topic.as_deref(),
            sort: query.sort.to_store(),
            descending: order == SortOrder::Desc,
            after,
            limit: limit + 1,
        },
    )
    .await?;
    // The filter in SQL and the check agree (tested); the check runs on every row all the same, with the
    // grants the search read (no query per row).
    let mut items = Vec::with_capacity(rows.len());
    for found in rows {
        let row = resolver.remember(found)?;
        let position = repo_position(&row, query.sort, order);
        let id: RepoId = row.id;
        match resolver
            .authorize(Db::Reader(ctx.store()), Some(row), Wanted::REPOSITORY)
            .await
        {
            Ok(granted) => items.push((position, repos::output(ctx, &granted)?)),
            Err(_) => tracing::error!(repo = %id, "the search filter showed a repository the check refuses"),
        }
    }
    Ok(Page::from_probe(
        items,
        limit,
        |(position, _)| Cursor::encode(REPOS_SEARCH, position),
        |(_, item)| item,
    ))
}

/// Searches organizations by name and display name: those the actor may see.
///
/// Errors: `Unauthenticated` (an anonymous actor when the instance hides discovery or requires signing
/// in), `Forbidden` (a token without `read:organization`); `Invalid` on `text` (`too_long`) or `cursor`.
pub async fn search_organizations(
    ctx: &Ctx,
    actor: &Actor,
    query: OrganizationSearch,
    page: PageRequest,
) -> Result<Page<Organization>, Error> {
    gate(ctx, actor)?;
    no_stars(query.sort)?;
    org_policy::read(actor, ctx.instance().require_sign_in)?;
    let text = needle(query.text.as_deref())?;
    let order = query.order.unwrap_or_else(|| query.sort.natural_order());
    let position: Option<Position> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(ORGS_SEARCH))
        .transpose()?;
    let after = position
        .as_ref()
        .map(|position| position.after(query.sort, order))
        .transpose()?;
    let limit = page.limit();
    let rows = store::search_orgs(
        ctx.store().reader(),
        &SearchOrgs {
            visible: org_policy::listing(actor),
            viewer: org_policy::viewer(actor),
            text: text.as_deref(),
            sort: query.sort.to_store(),
            descending: order == SortOrder::Desc,
            after,
            limit: limit + 1,
        },
    )
    .await?;
    let rows = rows
        .into_iter()
        .map(|row| {
            let time = if query.sort == Sort::Created {
                row.created_at
            } else {
                row.updated_at
            };
            let position = Position::new(query.sort, order, &row.lower_name, time, 0, row.id.get());
            Ok((position, orgs::output(row)?))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        rows,
        limit,
        |(position, _)| Cursor::encode(ORGS_SEARCH, position),
        |(_, item)| item,
    ))
}

fn repo_position(row: &RepoRow, sort: Sort, order: SortOrder) -> Position {
    let time = if sort == Sort::Created {
        row.created_at
    } else {
        row.updated_at
    };
    Position::new(sort, order, &row.lower_name, time, row.star_count, row.id.get())
}

/// Searches users by name and display name (administrators: and e-mail address). Disabled users are
/// shown to administrators and `System` only.
///
/// Errors: `Unauthenticated` (an anonymous actor when the instance hides discovery), `Forbidden` (a
/// token without `read:user`); `Invalid` on `text` (`too_long`) or `cursor`.
pub async fn search_users(
    ctx: &Ctx,
    actor: &Actor,
    query: UserSearch,
    page: PageRequest,
) -> Result<Page<UserSummary>, Error> {
    gate(ctx, actor)?;
    no_stars(query.sort)?;
    policy::read(actor)?;
    let text = needle(query.text.as_deref())?;
    let order = query.order.unwrap_or_else(|| query.sort.natural_order());
    let position: Option<Position> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(USERS_SEARCH))
        .transpose()?;
    let after = position
        .as_ref()
        .map(|position| position.after(query.sort, order))
        .transpose()?;
    let all = policy::sees_all(actor);
    let limit = page.limit();

    let rows = store::search_users(
        ctx.store().reader(),
        &SearchUsers {
            text: text.as_deref(),
            match_email: all,
            include_disabled: all,
            sort: query.sort.to_store(),
            descending: order == SortOrder::Desc,
            after,
            limit: limit + 1,
        },
    )
    .await?;
    let rows = rows
        .into_iter()
        .map(|row| {
            let time = if query.sort == Sort::Created {
                row.created_at
            } else {
                row.updated_at
            };
            let position = Position::new(query.sort, order, &row.lower_name, time, 0, row.id.get());
            Ok((position, summary_from_row(row, actor)?))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        rows,
        limit,
        |(position, _)| Cursor::encode(USERS_SEARCH, position),
        |(_, item)| item,
    ))
}
