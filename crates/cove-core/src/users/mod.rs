//! User accounts (E04.1): create, get, list, update, disable and enable users, passwords and signing in;
//! the first administrator of an instance (E04.3, `bootstrap.rs`).
//!
//! [`create_user`] and [`list_users`] are the sample command and query of the service conventions
//! (docs/dev/services.md). Who may do what is decided in `policy.rs`; the forms of names and e-mail
//! addresses (Gitea's rules) are in `rules.rs`; passwords in `password.rs`.

mod admin;
mod badges;
mod blocks;
mod bootstrap;
mod commit_authors;
pub(crate) mod deletion;
mod export;
pub(crate) mod password;
pub(crate) mod policy;
pub(crate) mod profile;
mod registration;
pub mod reverse_proxy;
pub(crate) mod rules;

use crate::security_log::{NewEntry, kinds};
use cove_store::Timestamp;
use cove_store::ids::{SessionId, UserId};
use cove_store::meta;
use cove_store::users::{self as store, ListUsers, NewUser, UserRow, UserUpdate};
use serde::{Deserialize, Serialize};

pub use self::admin::{delete_user, rename_user, require_admin};
pub use self::badges::{
    BADGES_PER_REQUEST_MAX, BADGES_PER_USER_MAX, Badge, SLUG_MAX_LEN, add_badges, list_badges, remove_badges,
};
pub(crate) use self::blocks::ensure_not_blocked;
pub use self::blocks::{
    BlockOwner, BlockedUser, NOTE_MAX_LEN, block_user, is_blocking, list_blocked_users, unblock_user,
};
pub use self::bootstrap::{BOOTSTRAP_TOKEN_NAME, CreatedAdmin, admin_exists, bootstrap_admin, create_admin};
pub use self::commit_authors::{CommitAuthor, MAX_AUTHOR_LOOKUP, commit_authors};
pub use self::deletion::{
    DEFAULT_GRACE_DAYS, DeletionBlockers, MAX_GRACE_DAYS, OwnedRepository, PurgeReport,
    RequestAccountDeletion, ScheduledDeletion, SoleOwnedOrganization, account_deletion_blockers,
    account_deletion_grace_days, account_deletion_status, cancel_account_deletion, purge_deleted_accounts,
    request_account_deletion, set_account_deletion_grace_days,
};
pub use self::export::{AccountExport, EXPORT_ITEMS_MAX, export_account};
pub use self::password::{PASSWORD_MAX_LEN, PASSWORD_MIN_LEN, Password, PasswordParams};
pub use self::profile::{
    AVATAR_MAX_UPLOAD_BYTES, AVATAR_PIXELS, Avatar, BIOGRAPHY_MAX_LEN, Preferences, Profile, Theme,
    UpdatePreferences, UpdateProfile, WEBSITE_MAX_LEN, avatar, get_preferences, get_profile, remove_avatar,
    remove_organization_avatar, set_avatar, set_organization_avatar, update_preferences, update_profile,
};
pub use self::registration::{
    EMAIL_DOMAINS_MAX, Register, Registered, RegistrationPolicy, RegistrationSettings,
    UpdateRegistrationSettings, approve_user, get_registration_settings, is_pending_approval,
    list_pending_users, register, registration_policy, update_registration_settings,
};
pub(crate) use self::registration::{
    REGISTRATION_POLICY_KEY, create_external_account, email_domain_allowed, external_registration_rules,
};
pub use self::rules::{DISPLAY_NAME_MAX_LEN, EMAIL_MAX_LEN, NAME_MAX_LEN};
use crate::actor::{Actor, UserActor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, UserCreated};
use crate::page::{Cursor, Page, PageRequest};
use crate::sessions::{self, Rotated};
use crate::uow::UnitOfWork;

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

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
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

/// Which user: by id or by name (without regard to case). In JSON a number or a string.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum UserRef {
    /// By id.
    Id(UserId),
    /// By name.
    Name(String),
}

impl From<UserId> for UserRef {
    fn from(id: UserId) -> Self {
        Self::Id(id)
    }
}

impl From<&str> for UserRef {
    fn from(name: &str) -> Self {
        Self::Name(name.to_owned())
    }
}

impl From<String> for UserRef {
    fn from(name: String) -> Self {
        Self::Name(name)
    }
}

/// Input of [`create_user`]. Build it with `..Default::default()` so new optional fields do not break
/// callers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct CreateUser {
    /// The name (Gitea's rules): ASCII letters, digits, `-`, `_` and `.`, starting with a letter or digit,
    /// at most [`NAME_MAX_LEN`] characters, not reserved.
    pub name: String,
    /// The e-mail address, at most [`EMAIL_MAX_LEN`] bytes.
    pub email: String,
    /// The display name, at most [`DISPLAY_NAME_MAX_LEN`] characters; spaces around it are removed.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Make the user an administrator of the instance.
    #[serde(default)]
    pub is_admin: bool,
    /// The password; without one the user cannot sign in with a password until one is set.
    #[serde(default)]
    pub password: Option<Password>,
}

/// Filter of [`list_users`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UserQuery {
    /// Only users whose name starts with this text (without regard to case).
    #[serde(default)]
    pub name_prefix: Option<String>,
}

/// Input of [`update_user`]: fields left `None` stay as they are.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateUser {
    /// The user to change.
    pub user: UserRef,
    /// A new display name (empty removes it).
    #[serde(default)]
    pub display_name: Option<String>,
    /// A new e-mail address.
    #[serde(default)]
    pub email: Option<String>,
    /// Grant or revoke the administrator flag (administrators only).
    #[serde(default)]
    pub is_admin: Option<bool>,
}

impl UpdateUser {
    /// A change of `user` that changes nothing yet.
    pub fn of(user: impl Into<UserRef>) -> Self {
        Self {
            user: user.into(),
            display_name: None,
            email: None,
            is_admin: None,
        }
    }
}

/// Input of [`set_password`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SetPassword {
    /// Whose password.
    pub user: UserRef,
    /// The current password: required when users change their own password, not when an
    /// administrator or `System` sets it.
    #[serde(default)]
    pub current: Option<Password>,
    /// The new password.
    pub new: Password,
}

/// Input of [`authenticate`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Credentials {
    /// The user's name or e-mail address (without regard to case).
    pub login: String,
    /// The password.
    pub password: Password,
}

/// The result of [`authenticate`]: the user and the actor to act as from now on.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Authenticated {
    /// The user, with the private fields.
    pub user: User,
    /// The actor of the signed-in user.
    pub actor: Actor,
}

/// The list name inside the cursors of [`list_users`].
const USERS_LIST: &str = "users";

/// Creates a user account. Administrators and `System` only. A password is hashed before the
/// transaction starts.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `name` (`required`, `too_long`, `invalid`,
/// `reserved`), `email`, `display_name`, `password` (`too_short`, `too_long`, `too_common`); `Conflict`
/// with [`codes::NAME_TAKEN`] (also when an organization has the name: one namespace) or
/// [`codes::EMAIL_TAKEN`]. Publishes [`Event::UserCreated`].
pub async fn create_user(ctx: &Ctx, actor: &Actor, input: CreateUser) -> Result<User, Error> {
    // 1. Permission, before anything about the input is revealed.
    policy::manage(actor)?;

    // 2. Validation (every field, all errors at once) and the slow hashing, before the transaction.
    let new = prepare_user(ctx, input).await?;

    // 3. One transaction: check, write, record the event.
    let mut uow = ctx.write(actor).await?;
    let row = insert_user(&mut uow, new, UserState::Active).await?;

    // 4. Commit; the events are delivered after it.
    uow.commit().await?;

    // 5. Typed output, as this actor may see it.
    user_from_row(row, actor)
}

/// A validated new user with its password hashed: [`create_user`] and the bootstrap prepare it before
/// their transaction.
struct NewUserInput {
    input: CreateUser,
    display_name: String,
    lower_name: String,
    lower_email: String,
    password_hash: Option<String>,
}

/// Validates every field of `input` (all errors at once) and hashes the password. The hashing happens
/// here, before the transaction, so the writer is never held while hashing.
async fn prepare_user(ctx: &Ctx, input: CreateUser) -> Result<NewUserInput, Error> {
    let display_name = input.display_name.as_deref().unwrap_or("").trim().to_owned();
    let mut v = Validation::new();
    v.check("name", rules::check_name(&input.name));
    v.check("email", rules::check_email(&input.email));
    v.check("display_name", rules::check_display_name(&display_name));
    if let Some(password) = &input.password {
        v.check("password", password::check_password(password));
    }
    v.finish()?;
    let password_hash = match &input.password {
        Some(password) => Some(ctx.passwords().hash(password).await?),
        None => None,
    };
    Ok(NewUserInput {
        lower_name: rules::lower_name(&input.name),
        lower_email: rules::lower_email(&input.email),
        display_name,
        password_hash,
        input,
    })
}

/// Inserts a prepared user inside a command's transaction and records [`Event::UserCreated`].
///
/// Errors: `Conflict` with [`codes::NAME_TAKEN`] or [`codes::EMAIL_TAKEN`].
async fn insert_user(uow: &mut UnitOfWork, new: NewUserInput, state: UserState) -> Result<UserRow, Error> {
    let taken = store::taken(uow.tx(), &new.lower_name, &new.lower_email, None).await?;
    if taken.name {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    if taken.email {
        return Err(Error::conflict(codes::EMAIL_TAKEN));
    }
    // The name is taken back from a renamed organization that left it behind. Ported from Gitea (MIT),
    // models/user/redirect.go (`DeleteUserRedirect` on creation), see THIRD-PARTY-NOTICES.md.
    if taken.redirect {
        cove_store::orgs::delete_owner_redirect(uow.tx(), &new.lower_name).await?;
    }
    let now = uow.now();
    let input = new.input;
    let id = store::insert(
        uow.tx(),
        &NewUser {
            name: &input.name,
            lower_name: &new.lower_name,
            email: &input.email,
            lower_email: &new.lower_email,
            display_name: &new.display_name,
            is_admin: input.is_admin,
            state: state.as_db(),
            password_hash: new.password_hash.as_deref(),
            now,
        },
    )
    .await?;
    uow.publish(Event::UserCreated(UserCreated::new(id, &input.name)));
    Ok(UserRow {
        id,
        name: input.name,
        lower_name: new.lower_name,
        email: input.email,
        lower_email: new.lower_email,
        display_name: new.display_name,
        is_admin: input.is_admin,
        state: state.as_db().to_owned(),
        created_at: now,
        updated_at: now,
    })
}

/// A user's profile; the private fields only as [`User::private`] allows.
///
/// Errors: `NotFound`, `Forbidden` (a token without `read:user`).
pub async fn get_user(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<User, Error> {
    policy::read(actor)?;
    let row = load(ctx, &user).await?;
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

/// Changes a user's display name, e-mail address or administrator flag. Users change their own profile;
/// administrators and `System` change anyone's, and only they change the administrator flag.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `display_name`, `email`; `Conflict`
/// with [`codes::EMAIL_TAKEN`] or [`codes::LAST_ADMIN`] (revoking the flag of the last active
/// administrator).
pub async fn update_user(ctx: &Ctx, actor: &Actor, input: UpdateUser) -> Result<User, Error> {
    policy::signed_in(actor)?;
    let display_name = input.display_name.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(display_name) = display_name {
        v.check("display_name", rules::check_display_name(display_name));
    }
    if let Some(email) = &input.email {
        v.check("email", rules::check_email(email));
    }

    let mut uow = ctx.write(actor).await?;
    let mut row = load_in(&mut uow, &input.user).await?;
    policy::update(actor, row.id)?;
    if input.is_admin.is_some_and(|flag| flag != row.is_admin) {
        policy::manage(actor)?;
    }
    v.finish()?;

    let mut email_changed = false;
    if let Some(email) = input.email {
        let lower_email = rules::lower_email(&email);
        if lower_email != row.lower_email && store::email_taken(uow.tx(), &lower_email, row.id).await? {
            return Err(Error::conflict(codes::EMAIL_TAKEN));
        }
        if lower_email != row.lower_email || email != row.email {
            // The new address is the primary one. One that the user typed themself is unverified until the
            // link mailed to it is followed (E13.5); an administrator vouches for the address they set.
            let by_self = actor.user_id() == Some(row.id);
            let now = uow.now();
            let verified = (!by_self).then_some(now);
            let email_id =
                cove_store::mail::replace_primary(uow.tx(), row.id, &email, &lower_email, verified, now)
                    .await?;
            if by_self {
                crate::mail::accounts::issue_verification(ctx, &mut uow, row.id, &row.name, email_id, &email)
                    .await?;
            }
            row.email = email;
            row.lower_email = lower_email;
            email_changed = true;
        }
    }
    if let Some(display_name) = display_name {
        row.display_name = display_name.to_owned();
    }
    if let Some(is_admin) = input.is_admin {
        if row.is_admin && !is_admin && UserState::from_db(&row.state)? == UserState::Active {
            ensure_other_admin(&mut uow, row.id).await?;
        }
        if row.is_admin != is_admin {
            // Privileges changed: the user's sessions end, so none outlives the change (E04.10).
            sessions::rotate_in(uow.tx(), row.id, None).await?;
        }
        row.is_admin = is_admin;
    }
    row.updated_at = uow.now();
    write_row(&mut uow, &row).await?;
    uow.audit(
        NewEntry::new(kinds::USER_UPDATED)
            .subject(row.id)
            .detail("email_changed", email_changed)
            .detail("is_admin", row.is_admin),
    );
    uow.commit().await?;
    user_from_row(row, actor)
}

/// Disables an account: the user can no longer sign in. Administrators and `System` only. Disabling a
/// disabled account changes nothing.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` with [`codes::LAST_ADMIN`].
pub async fn disable_user(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<User, Error> {
    set_state(ctx, actor, user, UserState::Disabled).await
}

/// Enables a disabled account again; a pending deletion of the account is cancelled. Administrators and
/// `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn enable_user(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<User, Error> {
    set_state(ctx, actor, user, UserState::Active).await
}

async fn set_state(ctx: &Ctx, actor: &Actor, user: UserRef, state: UserState) -> Result<User, Error> {
    policy::manage(actor)?;
    let mut uow = ctx.write(actor).await?;
    let mut row = load_in(&mut uow, &user).await?;
    let current = UserState::from_db(&row.state)?;
    if current == state {
        return user_from_row(row, actor);
    }
    if state == UserState::Disabled && row.is_admin {
        ensure_other_admin(&mut uow, row.id).await?;
    }
    row.state = state.as_db().to_owned();
    row.updated_at = uow.now();
    write_row(&mut uow, &row).await?;
    if state == UserState::Active {
        // Enabling a sign-up that waits for approval approves it.
        cove_store::registration::remove_pending(uow.tx(), row.id).await?;
        // And enabling an account whose deletion is pending cancels the deletion.
        cove_store::account::set_deletion_due(uow.tx(), row.id, None).await?;
    }
    let kind = if state == UserState::Active {
        kinds::USER_ENABLED
    } else {
        kinds::USER_DISABLED
    };
    uow.audit(NewEntry::new(kind).subject(row.id));
    uow.commit().await?;
    user_from_row(row, actor)
}

/// Sets a user's password. Users (administrators too) change their own with the current password;
/// administrators and `System` set other users' passwords without it.
///
/// Every session of the user ends with the change (rotation, E04.10); [`set_password_keeping`] keeps one.
///
/// Errors: `Unauthenticated`, `NotFound`, `Forbidden`; `Invalid` on `current` (`required`, `incorrect`)
/// and `new` (`too_short`, `too_long`, `too_common`).
pub async fn set_password(ctx: &Ctx, actor: &Actor, input: SetPassword) -> Result<(), Error> {
    set_password_in(ctx, actor, input, None).await.map(|_| ())
}

/// Like [`set_password`], for a user changing their own password in a browser: the session `keep` stays
/// and gets a new value (returned for the cookie), all other sessions end.
///
/// Errors: as [`set_password`].
pub async fn set_password_keeping(
    ctx: &Ctx,
    actor: &Actor,
    input: SetPassword,
    keep: SessionId,
) -> Result<Rotated, Error> {
    set_password_in(ctx, actor, input, Some(keep)).await
}

async fn set_password_in(
    ctx: &Ctx,
    actor: &Actor,
    input: SetPassword,
    keep: Option<SessionId>,
) -> Result<Rotated, Error> {
    policy::signed_in(actor)?;
    let row = load(ctx, &input.user).await?;
    policy::update(actor, row.id)?;
    let mut v = Validation::new();
    v.check("new", password::check_password(&input.new));
    v.finish()?;

    if actor.user_id() == Some(row.id) {
        // Changing the own password needs the current one, so a stolen session cannot lock the user out.
        let Some(current) = &input.current else {
            return Err(Error::invalid("current", codes::REQUIRED));
        };
        let stored = store::password_hash(ctx.store().reader(), row.id)
            .await?
            .ok_or(Error::NotFound)?;
        let outcome = ctx.passwords().verify(current, stored.as_deref()).await?;
        if !matches!(outcome, password::Verified::Match { .. }) {
            return Err(Error::invalid("current", codes::INCORRECT));
        }
    }

    let hash = ctx.passwords().hash(&input.new).await?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::set_password_hash(uow.tx(), row.id, Some(&hash), now).await?;
    let rotated = sessions::rotate_in(uow.tx(), row.id, keep).await?;
    uow.audit(
        NewEntry::new(kinds::PASSWORD_CHANGED)
            .subject(row.id)
            .detail("by_admin", actor.user_id() != Some(row.id)),
    );
    uow.commit().await?;
    Ok(rotated)
}

/// Signs in with a name or e-mail address and a password, and returns the user and the actor to act as.
/// The actor asking does not matter (usually [`Actor::Anonymous`]).
///
/// The work is the same whether the user exists or not: an unknown user, and one without a password,
/// is verified against a dummy hash with the instance's parameters. A hash made with older parameters is
/// replaced by one with the current parameters after a successful sign-in.
///
/// Errors: `Unauthenticated` (unknown user or wrong password, not told apart); `Forbidden` (the password
/// is right but the account is disabled).
pub async fn authenticate(ctx: &Ctx, actor: &Actor, input: Credentials) -> Result<Authenticated, Error> {
    let _ = actor;
    let password = &input.password;
    if input.login.is_empty() || password.expose().len() > password::PASSWORD_MAX_BYTES {
        // Neither can match a user; refused without looking anyone up.
        return Err(Error::Unauthenticated);
    }
    let found = store::find_login(ctx.store().reader(), &input.login.to_lowercase()).await?;
    let stored = found.as_ref().and_then(|login| login.password_hash.as_deref());
    let outcome = ctx.passwords().verify(password, stored).await?;
    let (Some(login), password::Verified::Match { rehash }) = (found, outcome) else {
        return Err(Error::Unauthenticated);
    };
    let mut row = login.user;
    if ctx.instance().local_passwords_disabled && !row.is_admin {
        // Local passwords are off (E04.15); only site administrators keep theirs as a fallback. Answered
        // like a wrong password, so the switch does not tell who has an account.
        return Err(Error::Unauthenticated);
    }
    if UserState::from_db(&row.state)? == UserState::Disabled {
        // The right password during the grace period of an account deletion cancels the deletion (E04.11).
        if cove_store::account::deletion_due(ctx.store().reader(), row.id)
            .await?
            .is_none()
        {
            return Err(Error::Forbidden);
        }
        let mut uow = ctx.write(&Actor::System).await?;
        deletion::cancel_in(&mut uow, row.clone()).await?;
        uow.commit().await?;
        row.state = UserState::Active.as_db().to_owned();
    }
    if rehash && let Some(old) = login.password_hash.as_deref() {
        rehash_password(ctx, row.id, old, password).await;
    }
    let actor = Actor::User(UserActor::new(row.id, row.is_admin));
    let user = user_from_row(row, &actor)?;
    Ok(Authenticated { user, actor })
}

/// Whether `password` is the user's current password (`false` for a user without a password). For services
/// that ask a signed-in user to confirm the password before a sensitive change.
///
/// Errors: `NotFound`.
pub(crate) async fn verify_password(ctx: &Ctx, user: UserId, password: &Password) -> Result<bool, Error> {
    if password.expose().len() > password::PASSWORD_MAX_BYTES {
        return Ok(false);
    }
    let stored = store::password_hash(ctx.store().reader(), user)
        .await?
        .ok_or(Error::NotFound)?;
    let outcome = ctx.passwords().verify(password, stored.as_deref()).await?;
    Ok(matches!(outcome, password::Verified::Match { .. }))
}

/// The user and actor of a sign-in that was proven by other means than a password (a passkey, or the second
/// factor after the password).
///
/// Errors: `NotFound`, `Forbidden` (a disabled account).
pub(crate) async fn authenticated_for(ctx: &Ctx, user: UserId) -> Result<Authenticated, Error> {
    let row = load(ctx, &UserRef::Id(user)).await?;
    if UserState::from_db(&row.state)? == UserState::Disabled {
        return Err(Error::Forbidden);
    }
    let actor = Actor::User(UserActor::new(row.id, row.is_admin));
    let user = user_from_row(row, &actor)?;
    Ok(Authenticated { user, actor })
}

/// Replaces a hash made with older parameters. A failure is logged; the sign-in still succeeds.
async fn rehash_password(ctx: &Ctx, user: UserId, old: &str, password: &Password) {
    let result = async {
        let new = ctx.passwords().hash(password).await?;
        let mut tx = ctx.store().write().await?;
        store::replace_password_hash(&mut tx, user, old, &new).await?;
        tx.commit().await?;
        Ok::<_, Error>(())
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(user = %user, error = %error, "could not rehash a password with the new parameters");
    }
}

/// The actor of a user, for `System` only: local administration acting for a user, jobs, tests. Sessions
/// and tokens get their actors when they are resolved.
///
/// Errors: `Unauthenticated`, `Forbidden` (any actor but `System`, and a disabled user), `NotFound`.
pub async fn user_actor(ctx: &Ctx, actor: &Actor, user: UserRef) -> Result<Actor, Error> {
    policy::act_for_others(actor)?;
    let row = load(ctx, &user).await?;
    if UserState::from_db(&row.state)? == UserState::Disabled {
        return Err(Error::Forbidden);
    }
    Ok(Actor::User(UserActor::new(row.id, row.is_admin)))
}

/// The instance's password hashing parameters. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn password_params(ctx: &Ctx, actor: &Actor) -> Result<PasswordParams, Error> {
    policy::manage(actor)?;
    Ok(ctx.passwords().params())
}

/// Changes the instance's password hashing parameters. New hashes use them at once; existing hashes are
/// replaced at their user's next sign-in. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `memory_kib`, `iterations`, `parallelism`
/// (`out_of_range`, see the bounds of [`PasswordParams`]).
pub async fn set_password_params(ctx: &Ctx, actor: &Actor, params: PasswordParams) -> Result<(), Error> {
    policy::manage(actor)?;
    params.validate()?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    meta::set(uow.tx(), password::PARAMS_KEY, &params.to_meta(), now).await?;
    uow.audit(NewEntry::new(kinds::PASSWORD_PARAMS_CHANGED));
    uow.commit().await?;
    ctx.passwords().set_params(params);
    Ok(())
}

/// Loads the user a [`UserRef`] names from the last commit, or `NotFound`.
pub(crate) async fn load(ctx: &Ctx, user: &UserRef) -> Result<UserRow, Error> {
    let reader = ctx.store().reader();
    let row = match user {
        UserRef::Id(id) => store::get(reader, *id).await?,
        UserRef::Name(name) => store::get_by_lower_name(reader, &rules::lower_name(name)).await?,
    };
    row.ok_or(Error::NotFound)
}

/// The id of the user a [`UserRef`] names, as the actor may see them: `NotFound` for no such user (organizations are not users here), for an
/// organization and for a disabled account unless the actor sees every account.
pub(crate) async fn visible_user_id(ctx: &Ctx, actor: &Actor, user: &UserRef) -> Result<UserId, Error> {
    let row = load(ctx, user).await?;
    if row.state != "active" && !policy::sees_all(actor) {
        return Err(Error::NotFound);
    }
    Ok(row.id)
}

/// Loads the user a [`UserRef`] names inside a command's transaction, or `NotFound`.
async fn load_in(uow: &mut UnitOfWork, user: &UserRef) -> Result<UserRow, Error> {
    let row = match user {
        UserRef::Id(id) => store::get(uow.tx(), *id).await?,
        UserRef::Name(name) => store::get_by_lower_name(uow.tx(), &rules::lower_name(name)).await?,
    };
    row.ok_or(Error::NotFound)
}

/// `Conflict { last_admin }` unless an active administrator other than `user` exists.
async fn ensure_other_admin(uow: &mut UnitOfWork, user: UserId) -> Result<(), Error> {
    if store::other_active_admin_exists(uow.tx(), user).await? {
        Ok(())
    } else {
        Err(Error::conflict(codes::LAST_ADMIN))
    }
}

async fn write_row(uow: &mut UnitOfWork, row: &UserRow) -> Result<(), Error> {
    store::update(
        uow.tx(),
        row.id,
        &UserUpdate {
            email: &row.email,
            lower_email: &row.lower_email,
            display_name: &row.display_name,
            is_admin: row.is_admin,
            state: &row.state,
            now: row.updated_at,
        },
    )
    .await?;
    Ok(())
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

pub(crate) fn summary_from_row(row: UserRow, actor: &Actor) -> Result<UserSummary, Error> {
    let private = private_from_row(&row, actor)?;
    Ok(UserSummary {
        id: row.id,
        name: row.name,
        display_name: row.display_name,
        private,
    })
}
