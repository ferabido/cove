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
//! | `mcp_default_toolsets` | instance, repositories, code, pulls | the toolsets a new MCP session starts with (E03.21); a connection still chooses its own |
//! | `two_factor_external` | `password` | whether sign-ins through authentication sources ask for the second factor (E04.17): `password` (sources that check a password), `all` or `none` |
//! | `max_repositories_per_user` | 0 (no limit) | repositories a user may own (E14.14); administrators and organizations are not limited |
//! | `max_repository_size_mb` | 0 (no limit) | size a repository may grow to; a push over it is refused (E14.14) |
//! | `max_push_file_size_mb` | 0 (no limit) | the largest file a push may add (E14.14), checked in pre-receive |
//! | `max_upload_size_mb` | 0 (no limit) | the largest upload (attachments, avatars, release assets) (E14.14) |
//! | `code_search_enabled` | off | the default branches of all repositories are indexed for code search across repositories (E16.2); a job builds and keeps the index, switching it off removes it |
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
const CODE_SEARCH_KEY: &str = "search.code_enabled";
const USERS_CREATE_ORGS_KEY: &str = "organization.users_may_create";
const OAUTH_REGISTRATION_KEY: &str = "oauth.dynamic_registration";
const REQUIRE_TWO_FACTOR_KEY: &str = "auth.require_two_factor";
const MCP_TOOLSETS_KEY: &str = "mcp.default_toolsets";
const TWO_FACTOR_EXTERNAL_KEY: &str = "auth.two_factor_external";
const MAX_REPOSITORIES_KEY: &str = "limits.max_repositories_per_user";
const MAX_REPOSITORY_SIZE_KEY: &str = "limits.max_repository_size_mb";
const MAX_PUSH_FILE_KEY: &str = "limits.max_push_file_size_mb";
const MAX_UPLOAD_KEY: &str = "limits.max_upload_size_mb";

/// The toolsets of the MCP server, by name (kept equal to the registry of `cove-mcp` by a test there): the
/// names `mcp_default_toolsets` may hold.
pub const MCP_TOOLSETS: &[&str] = &[
    "instance",
    "users",
    "repositories",
    "code",
    "stars",
    "releases",
    "attachments",
    "packages",
    "access",
    "search",
    "organizations",
    "issues",
    "projects",
    "notifications",
    "applications",
    "admin",
    "code_write",
    "pulls",
    "reviews",
    "hooks",
    "protection",
    "mirrors",
    "wiki",
    "social",
    "pulls_advanced",
    "lfs",
    "actions",
    "surface",
];

/// The toolsets a new MCP session starts with until an administrator changes the setting.
pub const MCP_DEFAULT_TOOLSETS: &[&str] = &["instance", "repositories", "code", "pulls"];

/// The largest limit in megabytes (about one petabyte): limits above are refused as out of range.
pub const LIMIT_MB_MAX: u64 = 1 << 30;

/// The largest number of repositories one user may be limited to.
pub const MAX_REPOSITORIES_MAX: u32 = 1_000_000;

/// Whether sign-ins through authentication sources ask for the second factor (E04.17).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TwoFactorExternal {
    /// Sources that check a password (LDAP, SMTP) ask for it; OpenID Connect, OAuth2 and reverse-proxy
    /// sign-ins leave it to the provider.
    #[default]
    Password,
    /// Every sign-in through a source asks for it.
    All,
    /// No sign-in through a source asks for it.
    None,
}

impl TwoFactorExternal {
    /// The stored and displayed name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::All => "all",
            Self::None => "none",
        }
    }

    /// Parses the name.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "password" => Some(Self::Password),
            "all" => Some(Self::All),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// The longest audit retention, in days (about ten years).
pub const AUDIT_RETENTION_DAYS_MAX: u32 = 3650;

/// The instance settings that change at run time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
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
    /// The toolsets a new MCP session starts with (E03.21), by name, in the order of [`MCP_TOOLSETS`].
    pub mcp_default_toolsets: Vec<String>,
    /// Whether sign-ins through authentication sources ask for the second factor (E04.17).
    pub two_factor_external: TwoFactorExternal,
    /// Repositories one user may own; 0: no limit (E14.14).
    pub max_repositories_per_user: u32,
    /// The size a repository may grow to, in megabytes; 0: no limit.
    pub max_repository_size_mb: u64,
    /// The largest file a push may add, in megabytes; 0: no limit.
    pub max_push_file_size_mb: u64,
    /// The largest upload, in megabytes; 0: no limit.
    pub max_upload_size_mb: u64,
    /// The default branches are indexed for code search across repositories (E16.2).
    pub code_search_enabled: bool,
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
            mcp_default_toolsets: MCP_DEFAULT_TOOLSETS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            two_factor_external: TwoFactorExternal::Password,
            max_repositories_per_user: 0,
            max_repository_size_mb: 0,
            max_push_file_size_mb: 0,
            max_upload_size_mb: 0,
            code_search_enabled: false,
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
    /// The toolsets new MCP sessions start with (names from [`MCP_TOOLSETS`]); an empty list leaves only
    /// the discovery toolset.
    #[serde(default)]
    pub mcp_default_toolsets: Option<Vec<String>>,
    /// Whether sign-ins through authentication sources ask for the second factor.
    #[serde(default)]
    pub two_factor_external: Option<TwoFactorExternal>,
    /// Repositories one user may own, at most [`MAX_REPOSITORIES_MAX`]; 0 removes the limit.
    #[serde(default)]
    pub max_repositories_per_user: Option<u32>,
    /// Megabytes a repository may grow to, at most [`LIMIT_MB_MAX`]; 0 removes the limit.
    #[serde(default)]
    pub max_repository_size_mb: Option<u64>,
    /// Megabytes of the largest file a push may add, at most [`LIMIT_MB_MAX`]; 0 removes the limit.
    #[serde(default)]
    pub max_push_file_size_mb: Option<u64>,
    /// Megabytes of the largest upload, at most [`LIMIT_MB_MAX`]; 0 removes the limit.
    #[serde(default)]
    pub max_upload_size_mb: Option<u64>,
    /// Switch local passwords off for everybody but site administrators (needs an enabled authentication
    /// source), or on again.
    #[serde(default)]
    pub local_passwords_disabled: Option<bool>,
    /// Index the default branches for code search across repositories, or remove the index (E16.2). The
    /// index is built by a job in the background.
    #[serde(default)]
    pub code_search_enabled: Option<bool>,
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
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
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

    pub(crate) fn set_all(&self, settings: InstanceSettings) {
        self.set(settings);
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
    if let Some(text) = meta::get(store.reader(), MCP_TOOLSETS_KEY).await? {
        settings.mcp_default_toolsets = parse_toolsets(&text).ok_or(CtxError::InvalidSetting {
            key: MCP_TOOLSETS_KEY,
        })?;
    }
    if let Some(text) = meta::get(store.reader(), TWO_FACTOR_EXTERNAL_KEY).await? {
        settings.two_factor_external = TwoFactorExternal::parse(&text).ok_or(CtxError::InvalidSetting {
            key: TWO_FACTOR_EXTERNAL_KEY,
        })?;
    }
    if let Some(text) = meta::get(store.reader(), MAX_REPOSITORIES_KEY).await? {
        settings.max_repositories_per_user =
            text.parse()
                .ok()
                .filter(|n| *n <= MAX_REPOSITORIES_MAX)
                .ok_or(CtxError::InvalidSetting {
                    key: MAX_REPOSITORIES_KEY,
                })?;
    }
    for (key, field) in [
        (MAX_REPOSITORY_SIZE_KEY, &mut settings.max_repository_size_mb),
        (MAX_PUSH_FILE_KEY, &mut settings.max_push_file_size_mb),
        (MAX_UPLOAD_KEY, &mut settings.max_upload_size_mb),
    ] {
        if let Some(text) = meta::get(store.reader(), key).await? {
            *field = text
                .parse()
                .ok()
                .filter(|n| *n <= LIMIT_MB_MAX)
                .ok_or(CtxError::InvalidSetting { key })?;
        }
    }
    if let Some(text) = meta::get(store.reader(), CODE_SEARCH_KEY).await? {
        settings.code_search_enabled = text == "true";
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

/// The stored form of a toolset list: names separated by commas (an empty list is the empty text). `None`
/// when a name is not a toolset.
fn parse_toolsets(text: &str) -> Option<Vec<String>> {
    let names: Vec<&str> = text.split(',').filter(|name| !name.is_empty()).collect();
    normalize_toolsets(&names)
}

/// The names in the order of [`MCP_TOOLSETS`], each once; `None` when one is not a toolset.
fn normalize_toolsets<S: AsRef<str>>(names: &[S]) -> Option<Vec<String>> {
    if names.iter().any(|name| !MCP_TOOLSETS.contains(&name.as_ref())) {
        return None;
    }
    Some(
        MCP_TOOLSETS
            .iter()
            .filter(|known| names.iter().any(|name| name.as_ref() == **known))
            .map(|known| (*known).to_owned())
            .collect(),
    )
}

/// The toolsets a new MCP session starts with. Not a secret and needs no permission: the MCP server reads
/// it when a session opens.
pub fn mcp_default_toolsets(ctx: &Ctx) -> Vec<String> {
    ctx.instance().mcp_default_toolsets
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
    let toolsets = match &input.mcp_default_toolsets {
        Some(names) => {
            let normalized = normalize_toolsets(names);
            if normalized.is_none() {
                v.check("mcp_default_toolsets", Err(codes::INVALID));
            }
            normalized
        }
        None => None,
    };
    if input
        .max_repositories_per_user
        .is_some_and(|n| n > MAX_REPOSITORIES_MAX)
    {
        v.check("max_repositories_per_user", Err(codes::OUT_OF_RANGE));
    }
    for (name, value) in [
        ("max_repository_size_mb", input.max_repository_size_mb),
        ("max_push_file_size_mb", input.max_push_file_size_mb),
        ("max_upload_size_mb", input.max_upload_size_mb),
    ] {
        if value.is_some_and(|n| n > LIMIT_MB_MAX) {
            v.check(name, Err(codes::OUT_OF_RANGE));
        }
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
    if let Some(names) = toolsets {
        meta::set(uow.tx(), MCP_TOOLSETS_KEY, &names.join(","), now).await?;
        new.mcp_default_toolsets = names;
    }
    if let Some(mode) = input.two_factor_external {
        new.two_factor_external = mode;
        meta::set(uow.tx(), TWO_FACTOR_EXTERNAL_KEY, mode.as_str(), now).await?;
    }
    for (key, value, field) in [
        (
            MAX_REPOSITORY_SIZE_KEY,
            input.max_repository_size_mb,
            &mut new.max_repository_size_mb,
        ),
        (
            MAX_PUSH_FILE_KEY,
            input.max_push_file_size_mb,
            &mut new.max_push_file_size_mb,
        ),
        (
            MAX_UPLOAD_KEY,
            input.max_upload_size_mb,
            &mut new.max_upload_size_mb,
        ),
    ] {
        if let Some(value) = value {
            *field = value;
            meta::set(uow.tx(), key, &value.to_string(), now).await?;
        }
    }
    if let Some(n) = input.max_repositories_per_user {
        new.max_repositories_per_user = n;
        meta::set(uow.tx(), MAX_REPOSITORIES_KEY, &n.to_string(), now).await?;
    }
    if let Some(off) = input.local_passwords_disabled {
        new.local_passwords_disabled = off;
        let text = if off { "true" } else { "false" };
        meta::set(uow.tx(), crate::auth_sources::LOCAL_PASSWORDS_KEY, text, now).await?;
    }
    if let Some(on) = input.code_search_enabled {
        new.code_search_enabled = on;
        meta::set(uow.tx(), CODE_SEARCH_KEY, if on { "true" } else { "false" }, now).await?;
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
        ("mcp_default_toolsets", input.mcp_default_toolsets.is_some()),
        ("two_factor_external", input.two_factor_external.is_some()),
        (
            "max_repositories_per_user",
            input.max_repositories_per_user.is_some(),
        ),
        ("max_repository_size_mb", input.max_repository_size_mb.is_some()),
        ("max_push_file_size_mb", input.max_push_file_size_mb.is_some()),
        ("max_upload_size_mb", input.max_upload_size_mb.is_some()),
        (
            "local_passwords_disabled",
            input.local_passwords_disabled.is_some(),
        ),
        ("code_search_enabled", input.code_search_enabled.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, set)| set.then_some(name))
    .collect();
    uow.audit(NewEntry::new(kinds::SETTINGS_UPDATED).detail("changed", changed));
    uow.commit().await?;
    settings.set(new.clone());
    ctx.announce(crate::invalidation::SETTINGS).await;
    if input.code_search_enabled.is_some() {
        // Builds the index, or removes it; a failure is logged, the next scheduled run tries again.
        if let Err(error) = crate::search::index::queue_sync(ctx).await {
            tracing::warn!(%error, "cannot queue the code index job");
        }
    }
    Ok(new)
}
