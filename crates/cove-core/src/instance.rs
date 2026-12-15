//! Instance settings that change at run time (E05.3): stored in the `meta` table, loaded when the
//! context is built and kept in memory (the access check reads them on every call without a query),
//! read and changed by administrators and `System`.
//!
//! | Setting | Default | Meaning |
//! |---|---|---|
//! | `require_sign_in` | off | anonymous actors see nothing, not even public repositories |
//! | `discovery_requires_sign_in` | off | anonymous actors may not search repositories and users (`Unauthenticated`) |
//! | `repository_trash_days` | 7 | days a deleted repository stays in the trash before a job removes it |
//! | `audit_retention_days` | 90 | days the audit trail of tool calls is kept before a job purges it (0: forever) |
//! | `oauth_dynamic_registration` | on | clients may register themselves (RFC 7591) at the OAuth server, for MCP authorization |
//! | `require_two_factor` | off | users without a second factor (E04.8) must set one up after signing in |
//! | `local_passwords_disabled` | off | only site administrators may sign in with a password (E04.15); everybody else uses an authentication source or a passkey |
//! | `users_may_create_organizations` | on | users who are not administrators may create organizations (Gitea's `DISABLE_REGULAR_ORG_CREATION`, inverted) |
//!
//! Settings fixed at start (addresses, directories) are in the configuration of the binary, not here.

use crate::security_log::{NewEntry, kinds};
use std::sync::RwLock;

use cove_store::{Store, meta};
use serde::{Deserialize, Serialize};

use crate::actor::{Access, Actor, Scope, ScopeCategory};
use crate::ctx::{Ctx, CtxError};
use crate::error::{Error, Validation, codes};
use crate::users::RegistrationPolicy;

/// The longest trash period, in days (about ten years).
pub const REPOSITORY_TRASH_DAYS_MAX: u32 = 3650;

const REQUIRE_SIGN_IN_KEY: &str = "instance.require_sign_in";
const DISCOVERY_SIGN_IN_KEY: &str = "instance.discovery_requires_sign_in";
const TRASH_DAYS_KEY: &str = "repository.trash_days";
const AUDIT_RETENTION_KEY: &str = "audit.retention_days";
const USERS_CREATE_ORGS_KEY: &str = "organization.users_may_create";
const OAUTH_REGISTRATION_KEY: &str = "oauth.dynamic_registration";
const REQUIRE_TWO_FACTOR_KEY: &str = "auth.require_two_factor";

/// The longest audit retention, in days (about ten years).
pub const AUDIT_RETENTION_DAYS_MAX: u32 = 3650;

/// The instance settings that change at run time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct InstanceSettings {
    /// Anonymous actors see nothing: every service answers them `Unauthenticated`.
    pub require_sign_in: bool,
    /// Anonymous actors may not search (`discovery`), though they may still read what is public.
    pub discovery_requires_sign_in: bool,
    /// Days a deleted repository stays in the trash (0: until the next run of the purge job).
    pub repository_trash_days: u32,
    /// Days the audit trail of tool calls is kept (0: forever).
    pub audit_retention_days: u32,
    /// Users who are not administrators may create organizations (administrators always may).
    pub users_may_create_organizations: bool,
    /// Clients may register themselves at the OAuth server (RFC 7591), as MCP clients do: public clients
    /// with HTTPS or loopback redirect URIs, rate limited, deleted when unused.
    pub oauth_dynamic_registration: bool,
    /// Users without a second factor are sent to set one up after signing in, and may do nothing else
    /// on the web interface until they have (E04.8). Access tokens are not affected.
    pub require_two_factor: bool,
    /// Local passwords are off: people sign in through an authentication source (E04.15) or a passkey.
    /// Site administrators keep their passwords as a fallback, so a broken provider never locks the
    /// instance (also for git over HTTP). Needs at least one enabled source when it is switched on.
    pub local_passwords_disabled: bool,
    /// Who may register (E04.6); changed with
    /// [`update_registration_settings`](crate::users::update_registration_settings).
    pub registration: RegistrationPolicy,
}

impl Default for InstanceSettings {
    fn default() -> Self {
        Self {
            require_sign_in: false,
            discovery_requires_sign_in: false,
            repository_trash_days: 7,
            audit_retention_days: 90,
            users_may_create_organizations: true,
            oauth_dynamic_registration: true,
            require_two_factor: false,
            local_passwords_disabled: false,
            registration: RegistrationPolicy::Closed,
        }
    }
}

/// Input of [`update_instance_settings`]: fields left `None` stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UpdateInstanceSettings {
    /// Require signing in to see anything.
    #[serde(default)]
    pub require_sign_in: Option<bool>,
    /// Hide discovery (searching repositories and users) from anonymous actors.
    #[serde(default)]
    pub discovery_requires_sign_in: Option<bool>,
    /// Days a deleted repository stays in the trash, at most [`REPOSITORY_TRASH_DAYS_MAX`].
    #[serde(default)]
    pub repository_trash_days: Option<u32>,
    /// Days the audit trail is kept, at most [`AUDIT_RETENTION_DAYS_MAX`]; 0 keeps it forever.
    #[serde(default)]
    pub audit_retention_days: Option<u32>,
    /// Let users who are not administrators create organizations.
    #[serde(default)]
    pub users_may_create_organizations: Option<bool>,
    /// Let clients register themselves at the OAuth server.
    #[serde(default)]
    pub oauth_dynamic_registration: Option<bool>,
    /// Require every user to have a second factor (users without one enrol after signing in).
    #[serde(default)]
    pub require_two_factor: Option<bool>,
    /// Switch local passwords off for everybody but site administrators (needs an enabled authentication
    /// source), or on again.
    #[serde(default)]
    pub local_passwords_disabled: Option<bool>,
}

/// The settings in memory, and the lock that serializes their changes (so the memory always holds the
/// last committed values).
#[derive(Debug)]
pub(crate) struct Settings {
    current: RwLock<InstanceSettings>,
    changing: tokio::sync::Mutex<()>,
}

impl Settings {
    pub(crate) fn new(settings: InstanceSettings) -> Self {
        Self {
            current: RwLock::new(settings),
            changing: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) fn get(&self) -> InstanceSettings {
        *self.current.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the lock that serializes changes; hold it from the write to the call of
    /// [`set_registration`](Self::set_registration).
    pub(crate) async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.changing.lock().await
    }

    /// Records the registration policy that was committed (the caller holds [`lock`](Self::lock)).
    pub(crate) fn set_registration(&self, policy: RegistrationPolicy) {
        self.current
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .registration = policy;
    }

    fn set(&self, settings: InstanceSettings) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = settings;
    }
}

/// Reads the settings from the database; missing keys have their default.
pub(crate) async fn load(store: &Store) -> Result<InstanceSettings, CtxError> {
    let mut settings = InstanceSettings::default();
    if let Some(text) = meta::get(store.reader(), REQUIRE_SIGN_IN_KEY).await? {
        settings.require_sign_in = match text.as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(CtxError::InvalidSetting {
                    key: REQUIRE_SIGN_IN_KEY,
                });
            }
        };
    }
    if let Some(text) = meta::get(store.reader(), DISCOVERY_SIGN_IN_KEY).await? {
        settings.discovery_requires_sign_in = match text.as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(CtxError::InvalidSetting {
                    key: DISCOVERY_SIGN_IN_KEY,
                });
            }
        };
    }
    if let Some(text) = meta::get(store.reader(), USERS_CREATE_ORGS_KEY).await? {
        settings.users_may_create_organizations = match text.as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(CtxError::InvalidSetting {
                    key: USERS_CREATE_ORGS_KEY,
                });
            }
        };
    }
    if let Some(text) = meta::get(store.reader(), OAUTH_REGISTRATION_KEY).await? {
        settings.oauth_dynamic_registration = match text.as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(CtxError::InvalidSetting {
                    key: OAUTH_REGISTRATION_KEY,
                });
            }
        };
    }
    if let Some(text) = meta::get(store.reader(), REQUIRE_TWO_FACTOR_KEY).await? {
        settings.require_two_factor = match text.as_str() {
            "true" => true,
            "false" => false,
            _ => {
                return Err(CtxError::InvalidSetting {
                    key: REQUIRE_TWO_FACTOR_KEY,
                });
            }
        };
    }
    if let Some(text) = meta::get(store.reader(), crate::auth_sources::LOCAL_PASSWORDS_KEY).await? {
        settings.local_passwords_disabled = text == "true";
    }
    if let Some(text) = meta::get(store.reader(), crate::users::REGISTRATION_POLICY_KEY).await? {
        settings.registration =
            RegistrationPolicy::from_stored(&text).map_err(|_| CtxError::InvalidSetting {
                key: crate::users::REGISTRATION_POLICY_KEY,
            })?;
    }
    if let Some(text) = meta::get(store.reader(), TRASH_DAYS_KEY).await? {
        settings.repository_trash_days = text
            .parse()
            .ok()
            .filter(|days| *days <= REPOSITORY_TRASH_DAYS_MAX)
            .ok_or(CtxError::InvalidSetting { key: TRASH_DAYS_KEY })?;
    }
    if let Some(text) = meta::get(store.reader(), AUDIT_RETENTION_KEY).await? {
        settings.audit_retention_days = text
            .parse()
            .ok()
            .filter(|days| *days <= AUDIT_RETENTION_DAYS_MAX)
            .ok_or(CtxError::InvalidSetting {
                key: AUDIT_RETENTION_KEY,
            })?;
    }
    Ok(settings)
}

/// Administrators and `System`; an administrator's token needs the `admin` scope at `access`.
pub(crate) fn administer(actor: &Actor, access: Access) -> Result<(), Error> {
    match actor {
        Actor::System => Ok(()),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::DeployKey(_) => Err(Error::Forbidden),
        Actor::User(user) if user.is_admin() => Ok(()),
        Actor::Token(token) if token.is_admin() => {
            actor.require_scope(Scope::Category(access, ScopeCategory::Admin))
        }
        Actor::User(_) | Actor::Token(_) => Err(Error::Forbidden),
    }
}

/// Whether the instance requires signing in to see anything. Not a secret: an anonymous client needs to
/// know it to understand why its calls are refused.
pub fn require_sign_in(ctx: &Ctx) -> bool {
    ctx.instance().require_sign_in
}

/// The instance settings. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden` (also an administrator's token without `read:admin`).
pub async fn get_instance_settings(ctx: &Ctx, actor: &Actor) -> Result<InstanceSettings, Error> {
    administer(actor, Access::Read)?;
    Ok(ctx.instance())
}

/// Changes instance settings; they apply to the next service call. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden` (also an administrator's token without `write:admin`);
/// `Invalid` on `repository_trash_days` or `audit_retention_days` (`out_of_range`).
pub async fn update_instance_settings(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateInstanceSettings,
) -> Result<InstanceSettings, Error> {
    administer(actor, Access::Write)?;
    let mut v = Validation::new();
    if input
        .repository_trash_days
        .is_some_and(|days| days > REPOSITORY_TRASH_DAYS_MAX)
    {
        v.check("repository_trash_days", Err(codes::OUT_OF_RANGE));
    }
    if input
        .audit_retention_days
        .is_some_and(|days| days > AUDIT_RETENTION_DAYS_MAX)
    {
        v.check("audit_retention_days", Err(codes::OUT_OF_RANGE));
    }
    v.finish()?;
    if input.local_passwords_disabled == Some(true) && !crate::auth_sources::any_enabled(ctx).await? {
        return Err(Error::conflict(codes::LAST_SIGN_IN_METHOD));
    }

    let settings = ctx.settings();
    let _changing = settings.changing.lock().await;
    let mut new = settings.get();
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    if let Some(require) = input.require_sign_in {
        new.require_sign_in = require;
        let text = if require { "true" } else { "false" };
        meta::set(uow.tx(), REQUIRE_SIGN_IN_KEY, text, now).await?;
    }
    if let Some(require) = input.discovery_requires_sign_in {
        new.discovery_requires_sign_in = require;
        let text = if require { "true" } else { "false" };
        meta::set(uow.tx(), DISCOVERY_SIGN_IN_KEY, text, now).await?;
    }
    if let Some(days) = input.repository_trash_days {
        new.repository_trash_days = days;
        meta::set(uow.tx(), TRASH_DAYS_KEY, &days.to_string(), now).await?;
    }
    if let Some(days) = input.audit_retention_days {
        new.audit_retention_days = days;
        meta::set(uow.tx(), AUDIT_RETENTION_KEY, &days.to_string(), now).await?;
    }
    if let Some(may) = input.users_may_create_organizations {
        new.users_may_create_organizations = may;
        let text = if may { "true" } else { "false" };
        meta::set(uow.tx(), USERS_CREATE_ORGS_KEY, text, now).await?;
    }
    if let Some(allow) = input.oauth_dynamic_registration {
        new.oauth_dynamic_registration = allow;
        let text = if allow { "true" } else { "false" };
        meta::set(uow.tx(), OAUTH_REGISTRATION_KEY, text, now).await?;
    }
    if let Some(require) = input.require_two_factor {
        new.require_two_factor = require;
        let text = if require { "true" } else { "false" };
        meta::set(uow.tx(), REQUIRE_TWO_FACTOR_KEY, text, now).await?;
    }
    if let Some(off) = input.local_passwords_disabled {
        new.local_passwords_disabled = off;
        let text = if off { "true" } else { "false" };
        meta::set(uow.tx(), crate::auth_sources::LOCAL_PASSWORDS_KEY, text, now).await?;
    }
    let changed: Vec<&str> = [
        ("require_sign_in", input.require_sign_in.is_some()),
        (
            "discovery_requires_sign_in",
            input.discovery_requires_sign_in.is_some(),
        ),
        ("repository_trash_days", input.repository_trash_days.is_some()),
        ("audit_retention_days", input.audit_retention_days.is_some()),
        (
            "users_may_create_organizations",
            input.users_may_create_organizations.is_some(),
        ),
        (
            "oauth_dynamic_registration",
            input.oauth_dynamic_registration.is_some(),
        ),
        ("require_two_factor", input.require_two_factor.is_some()),
        (
            "local_passwords_disabled",
            input.local_passwords_disabled.is_some(),
        ),
    ]
    .into_iter()
    .filter_map(|(name, set)| set.then_some(name))
    .collect();
    uow.audit(NewEntry::new(kinds::SETTINGS_UPDATED).detail("changed", changed));
    uow.commit().await?;
    settings.set(new);
    Ok(new)
}
