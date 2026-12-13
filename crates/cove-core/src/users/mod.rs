//! User accounts: the sample command [`create_user`] and the sample query [`list_users`] of the service
//! conventions (docs/dev/services.md).

mod policy;
mod rules;

use cove_store::Timestamp;
use cove_store::ids::UserId;
use cove_store::users::{self as store, ListUsers, NewUser, UserRow};
use serde::{Deserialize, Serialize};

pub use self::rules::{DISPLAY_NAME_MAX_LEN, EMAIL_MAX_LEN, NAME_MAX_LEN};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, UserCreated};
use crate::page::{Cursor, Page, PageRequest};

/// The state of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserState {
    /// The user may sign in and act.
    Active,
    /// The user may not sign in; tokens and sessions stop working.
    Disabled,
}

impl UserState {
    fn as_db(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }

    fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "active" => Ok(Self::Active),
            "disabled" => Ok(Self::Disabled),
            other => {
                tracing::error!(state = other, "unknown user state in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// A user account as the actor may see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct User {
    /// The id.
    pub id: UserId,
    /// The name, unique without regard to case.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// When the account was created.
    pub created_at: Timestamp,
    /// The private fields: present for the user themself and for administrators.
    pub private: Option<UserPrivate>,
}

/// The fields of an account that only the user and administrators see.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct UserPrivate {
    /// The e-mail address, unique without regard to case.
    pub email: String,
    /// Administrator of the instance.
    pub is_admin: bool,
    /// Active or disabled.
    pub state: UserState,
    /// When the account was last changed.
    pub updated_at: Timestamp,
}

/// A user in a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct UserSummary {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
    /// The private fields: present for the user themself and for administrators.
    pub private: Option<UserPrivate>,
}

/// Input of [`create_user`]. Build it with `..Default::default()` so new optional fields do not break
/// callers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CreateUser {
    /// The name: letters, digits, `-`, `_` and `.`; at most [`NAME_MAX_LEN`] characters.
    pub name: String,
    /// The e-mail address, at most [`EMAIL_MAX_LEN`] bytes.
    pub email: String,
    /// The display name, at most [`DISPLAY_NAME_MAX_LEN`] characters; spaces around it are removed.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Make the user an administrator of the instance.
    #[serde(default)]
    pub is_admin: bool,
}

/// Filter of [`list_users`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UserQuery {
    /// Only users whose name starts with this text (without regard to case).
    #[serde(default)]
    pub name_prefix: Option<String>,
}

/// The list name inside the cursors of [`list_users`].
const USERS_LIST: &str = "users";

/// Creates a user account. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `name`, `email`, `display_name`; `Conflict`
/// with [`codes::NAME_TAKEN`] or [`codes::EMAIL_TAKEN`]. Publishes [`Event::UserCreated`].
pub async fn create_user(ctx: &Ctx, actor: &Actor, input: CreateUser) -> Result<User, Error> {
    // 1. Permission, before anything about the input is revealed.
    policy::manage(actor)?;

    // 2. Validation: every field, all errors at once.
    let display_name = input.display_name.as_deref().unwrap_or("").trim();
    let mut v = Validation::new();
    v.check("name", rules::check_name(&input.name));
    v.check("email", rules::check_email(&input.email));
    v.check("display_name", rules::check_display_name(display_name));
    v.finish()?;
    let lower_name = rules::lower_name(&input.name);
    let lower_email = rules::lower_email(&input.email);

    // 3. One transaction: check, write, record the event.
    let mut uow = ctx.write(actor).await?;
    let taken = store::taken(uow.tx(), &lower_name, &lower_email, None).await?;
    if taken.name {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    if taken.email {
        return Err(Error::conflict(codes::EMAIL_TAKEN));
    }
    let now = uow.now();
    let state = UserState::Active;
    let id = store::insert(
        uow.tx(),
        &NewUser {
            name: &input.name,
            lower_name: &lower_name,
            email: &input.email,
            lower_email: &lower_email,
            display_name,
            is_admin: input.is_admin,
            state: state.as_db(),
            password_hash: None,
            now,
        },
    )
    .await?;
    uow.publish(Event::UserCreated(UserCreated::new(id, &input.name)));

    // 4. Commit; the events are delivered after it.
    uow.commit().await?;

    // 5. Typed output, as this actor may see it.
    let row = UserRow {
        id,
        name: input.name,
        lower_name,
        email: input.email,
        lower_email,
        display_name: display_name.to_owned(),
        is_admin: input.is_admin,
        state: state.as_db().to_owned(),
        created_at: now,
        updated_at: now,
    };
    user_from_row(row, actor)
}

/// Lists users ordered by name, one page at a time. Everyone may list; private fields only as
/// [`User::private`] allows.
///
/// Errors: `Forbidden` (a token without `read:user`); `Invalid` on `cursor`.
pub async fn list_users(
    ctx: &Ctx,
    actor: &Actor,
    query: UserQuery,
    page: PageRequest,
) -> Result<Page<UserSummary>, Error> {
    policy::read(actor)?;
    let after: Option<String> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(USERS_LIST))
        .transpose()?;
    let prefix = query.name_prefix.as_deref().map(rules::lower_name);
    let limit = page.limit();

    let rows = store::list(
        ctx.store().reader(),
        &ListUsers {
            lower_name_prefix: prefix.as_deref(),
            after: after.as_deref(),
            limit: limit + 1,
        },
    )
    .await?;
    let rows = rows
        .into_iter()
        .map(|row| Ok((row.lower_name.clone(), summary_from_row(row, actor)?)))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        rows,
        limit,
        |(key, _)| Cursor::encode(USERS_LIST, key),
        |(_, item)| item,
    ))
}

fn private_from_row(row: &UserRow, actor: &Actor) -> Result<Option<UserPrivate>, Error> {
    if !policy::sees_private(actor, row.id) {
        return Ok(None);
    }
    Ok(Some(UserPrivate {
        email: row.email.clone(),
        is_admin: row.is_admin,
        state: UserState::from_db(&row.state)?,
        updated_at: row.updated_at,
    }))
}

fn user_from_row(row: UserRow, actor: &Actor) -> Result<User, Error> {
    let private = private_from_row(&row, actor)?;
    Ok(User {
        id: row.id,
        name: row.name,
        display_name: row.display_name,
        created_at: row.created_at,
        private,
    })
}

fn summary_from_row(row: UserRow, actor: &Actor) -> Result<UserSummary, Error> {
    let private = private_from_row(&row, actor)?;
    Ok(UserSummary {
        id: row.id,
        name: row.name,
        display_name: row.display_name,
        private,
    })
}
