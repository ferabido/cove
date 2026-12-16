//! Authentication sources (E04.15) and the sign-in through them (E04.12): the framework that OpenID Connect
//! and OAuth2 providers use today and LDAP (E04.13) and SMTP (E04.16) plug into later. The developer guide
//! is `docs/dev/auth-sources.md`; this is the short form.
//!
//! - A **source** is a row of `auth_sources`: a kind, a name, an order, an enabled flag and the kind's typed
//!   settings ([`SourceConfig`], JSON; secrets sealed with the instance key, see `secrets`). Administrators
//!   add, change, reorder, test, disable and delete sources ([`create_auth_source`], ...). The sign-in page
//!   lists the enabled ones ([`list_sign_in_sources`]).
//! - An **identity** links an account to the stable subject a source gave it (`external_identities`).
//!   Accounts are linked from the user's settings ([`begin_external_link`]) or created by a first sign-in
//!   ([`complete_external_login`]) as far as the registration policy (E04.6) allows. Unlinking is refused
//!   when it would leave no way to sign in ([`unlink_identity`]).
//! - **Local passwords** can be switched off for everybody but site administrators
//!   (`local_passwords_disabled` among the [instance settings](crate::instance)).
//!
//! # Extension points of the other kinds
//!
//! A kind implements: its [`SourceConfig`] variant (and the names of its secret members in
//! [`SourceKind::secret_fields`]), validation in `SourceConfig::validate`, [`test_auth_source`] (the arm in
//! `test::test_connection`), and for password kinds the arm in `password::verify_password_source`, which
//! returns an [`ExternalProfile`]. Everything after that (finding or creating the account, the identity,
//! groups, the administrator flag, the session) is shared: `identity::finish_sign_in`.

mod config;
mod directory;
mod http;
mod identity;
mod ldap;
mod oidc;
mod password;
pub(crate) mod secrets;
mod smtp;
mod test;

use std::collections::HashMap;
use std::sync::Mutex;

use cove_store::Timestamp;
use cove_store::auth_sources::{self as store, NewSource, SourceRow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::instance::administer;
use crate::security_log::{NewEntry, kinds};

pub use config::{
    GROUP_MAPPINGS_MAX, GroupMapping, LDAP_SYNC_INTERVAL_MIN_SECS, LDAP_TIMEOUT_MAX_SECS, LdapConfig,
    LdapMode, LdapSecurity, NAME_MAX_LEN, OidcConfig, Provider, SignInPolicy, SmtpConfig, SmtpSecurity,
    SourceConfig, SourceKind,
};
pub use directory::{
    DirectoryError, LdapConnector, LdapEndpoint, LdapEntry, LdapScope, LdapSearch, LdapSession, SmtpAnswer,
    SmtpAuthenticator, SmtpLogin,
};
pub use http::{BoxFuture, ExternalHttp, HttpError, HttpRequest, HttpResponse, Method, RESPONSE_MAX_BYTES};
pub use identity::{ExternalProfile, Identity, list_identities, list_my_identities, unlink_identity};
pub use oidc::{
    CompleteExternal, ExternalLoginOutcome, ExternalLoginStart, begin_external_link, begin_external_login,
    callback_path, complete_external_login, purge_login_states,
};
pub use password::password_sign_in;
pub use test::TestOutcome;

/// The `meta` key of the instance setting that switches local passwords off.
pub(crate) const LOCAL_PASSWORDS_KEY: &str = "auth.local_passwords_disabled";

/// The most sources an instance has.
pub const SOURCES_MAX: usize = 50;

/// Cached discovery documents and key sets (in memory, per process).
#[derive(Debug, Default)]
pub(crate) struct Caches {
    entries: Mutex<HashMap<String, (Timestamp, Value)>>,
}

impl Caches {
    pub(crate) fn get(&self, key: &str, now: Timestamp, max_age: std::time::Duration) -> Option<Value> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let (at, value) = entries.get(key)?;
        (now.saturating_duration_since(*at) < max_age).then(|| value.clone())
    }

    pub(crate) fn put(&self, key: &str, now: Timestamp, value: Value) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() > 200 {
            entries.clear();
        }
        entries.insert(key.to_owned(), (now, value));
    }

    pub(crate) fn forget(&self, key: &str) {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).remove(key);
    }
}

// ---- Views ---------------------------------------------------------------------------------------------

/// What the last "test connection" found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastTest {
    /// When.
    pub at: Timestamp,
    /// Whether it worked.
    pub ok: bool,
    /// What it said: short, never a secret.
    pub message: String,
}

/// An authentication source as administrators see it. Secrets are never part of it: `config` has them left
/// out and `<name>_set` flags say whether they are set.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct AuthSource {
    /// The id.
    pub id: i64,
    /// The kind.
    pub kind: SourceKind,
    /// The name (shown on the sign-in button).
    pub name: String,
    /// Whether people can sign in with it.
    pub enabled: bool,
    /// The place in the order (1 is first).
    pub position: i64,
    /// The settings without secrets (a JSON object of the kind's [`SourceConfig`] variant).
    pub config: Value,
    /// The address the provider must redirect back to (OpenID Connect kinds).
    pub callback_url: Option<String>,
    /// How many accounts are linked to it.
    pub linked_accounts: i64,
    /// The last connection test, if any.
    pub last_test: Option<LastTest>,
    /// The last periodic synchronisation (LDAP sources with synchronisation on), if any.
    pub last_sync: Option<LastTest>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Time of the last change.
    pub updated_at: Timestamp,
}

/// A source as the sign-in page shows it (no settings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SignInSource {
    /// The id.
    pub id: i64,
    /// The name.
    pub name: String,
    /// The kind.
    pub kind: SourceKind,
    /// The provider preset (`github`, `google`, ...) for OpenID Connect kinds, else empty.
    pub provider: String,
}

/// Input of [`create_auth_source`].
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CreateAuthSource {
    /// The name, unique without regard to case, at most [`NAME_MAX_LEN`] characters.
    pub name: String,
    /// The settings; the variant is the kind.
    pub config: SourceConfig,
    /// Whether people can sign in with it at once (default: yes).
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Input of [`update_auth_source`]: fields left `None` stay as they are.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct UpdateAuthSource {
    /// The source.
    pub id: i64,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// Enable or disable.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Changes to the settings: the members to set (a JSON object with the names of the kind's settings);
    /// members left out keep their value, a `null` removes an optional one. A secret given as empty text
    /// keeps the stored one.
    #[serde(default)]
    pub settings: Option<Map<String, Value>>,
}

// ---- Helpers -------------------------------------------------------------------------------------------

fn check_name(name: &str) -> Result<String, Error> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::invalid("name", codes::REQUIRED));
    }
    if name.chars().count() > NAME_MAX_LEN || name.chars().any(char::is_control) {
        return Err(Error::invalid("name", codes::TOO_LONG));
    }
    Ok(name.to_owned())
}

fn kind_of(row: &SourceRow) -> Result<SourceKind, Error> {
    SourceKind::parse(&row.kind).ok_or_else(|| {
        tracing::error!(kind = %row.kind, "unknown authentication source kind in the database");
        Error::Internal
    })
}

/// The stored settings of a row with the secrets opened.
pub(crate) async fn load_config(ctx: &Ctx, row: &SourceRow) -> Result<SourceConfig, Error> {
    let mut value: Value = serde_json::from_str(&row.config).map_err(|_| Error::Internal)?;
    let names = config::secret_members(&value);
    if names
        .iter()
        .any(|name| value.get(*name).and_then(Value::as_str).is_some())
    {
        let key = secrets::instance_key(ctx).await?;
        for name in names {
            if let Some(Value::String(text)) = value.get_mut(*name)
                && secrets::is_sealed(text)
            {
                *text = secrets::open(&key, text)?;
            }
        }
    }
    serde_json::from_value(value).map_err(|error| {
        tracing::error!(%error, source = row.id, "an authentication source's settings do not parse");
        Error::Internal
    })
}

/// The JSON to store: the settings with every secret member sealed; a secret that is absent in `new` is
/// taken from `old` (already sealed).
async fn sealed_json(ctx: &Ctx, new: &SourceConfig, old: Option<&str>) -> Result<String, Error> {
    let mut value = serde_json::to_value(new).map_err(|_| Error::Internal)?;
    let old: Option<Value> = old.and_then(|text| serde_json::from_str(text).ok());
    let names = config::secret_members(&value);
    let key = secrets::instance_key(ctx).await?;
    if let Value::Object(map) = &mut value {
        for name in names {
            let given = map
                .get(*name)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            match given {
                Some(text) => {
                    map.insert((*name).to_owned(), Value::String(secrets::seal(&key, &text)?));
                }
                None => {
                    map.remove(*name);
                    if let Some(previous) = old.as_ref().and_then(|o| o.get(*name)) {
                        map.insert((*name).to_owned(), previous.clone());
                    }
                }
            }
        }
    }
    Ok(value.to_string())
}

/// The settings of a stored row for display: secrets removed, `<name>_set` flags added.
fn public_config(row: &SourceRow) -> Value {
    let mut value: Value = serde_json::from_str(&row.config).unwrap_or(Value::Null);
    let names = config::secret_members(&value);
    if let Value::Object(map) = &mut value {
        for name in names {
            let set = map
                .remove(*name)
                .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()));
            map.insert(format!("{name}_set"), Value::Bool(set));
        }
    }
    value
}

async fn view(ctx: &Ctx, row: SourceRow) -> Result<AuthSource, Error> {
    let kind = kind_of(&row)?;
    let linked = store::count_identities(ctx.store().reader(), row.id).await?;
    let last_sync = store::get_sync(ctx.store().reader(), row.id)
        .await?
        .map(|sync| LastTest {
            at: sync.synced_at,
            ok: sync.ok,
            message: sync.message,
        });
    Ok(AuthSource {
        last_sync,
        callback_url: (kind == SourceKind::Oidc)
            .then(|| format!("{}{}", ctx.base_url(), callback_path(row.id))),
        id: row.id,
        kind,
        enabled: row.enabled,
        position: row.position,
        config: public_config(&row),
        linked_accounts: linked,
        last_test: match (row.tested_at, row.test_ok) {
            (Some(at), Some(ok)) => Some(LastTest {
                at,
                ok,
                message: row.test_message.clone().unwrap_or_default(),
            }),
            _ => None,
        },
        name: row.name,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

// ---- Administration ------------------------------------------------------------------------------------

/// The sources in order. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`.
pub async fn list_auth_sources(ctx: &Ctx, actor: &Actor) -> Result<Vec<AuthSource>, Error> {
    administer(actor, Access::Read)?;
    let rows = store::list_sources(ctx.store().reader()).await?;
    let mut sources = Vec::with_capacity(rows.len());
    for row in rows {
        sources.push(view(ctx, row).await?);
    }
    Ok(sources)
}

/// One source. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn get_auth_source(ctx: &Ctx, actor: &Actor, id: i64) -> Result<AuthSource, Error> {
    administer(actor, Access::Read)?;
    let row = store::get_source(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    view(ctx, row).await
}

/// Adds a source at the end of the order. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `name` and on the settings' fields (`kind` with
/// the settings' fields); `Conflict` with [`codes::NAME_TAKEN`] or
/// [`codes::LIMIT_REACHED`] (more than [`SOURCES_MAX`]).
pub async fn create_auth_source(
    ctx: &Ctx,
    actor: &Actor,
    input: CreateAuthSource,
) -> Result<AuthSource, Error> {
    administer(actor, Access::Write)?;
    let name = check_name(&input.name)?;
    input.config.validate()?;
    let json = sealed_json(ctx, &input.config, None).await?;
    let mut uow = ctx.write(actor).await?;
    let lower = name.to_lowercase();
    if store::get_source_by_lower_name(uow.tx(), &lower).await?.is_some() {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    if store::list_sources(uow.tx()).await?.len() >= SOURCES_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = uow.now();
    let id = store::insert_source(
        uow.tx(),
        &NewSource {
            kind: input.config.kind().as_str(),
            name: &name,
            lower_name: &lower,
            enabled: input.enabled,
            config: &json,
            now,
        },
    )
    .await?;
    uow.audit(
        NewEntry::new(kinds::AUTH_SOURCE_CREATED)
            .detail("source", id)
            .detail("name", name.clone())
            .detail("kind", input.config.kind().as_str()),
    );
    uow.commit().await?;
    get_auth_source(ctx, actor, id).await
}

/// Changes a source. Administrators and `System` only. Changing the settings forgets cached discovery
/// documents and key sets of the source.
///
/// Errors: as [`create_auth_source`], and `NotFound`; `Invalid` on `config` (`invalid`) when the kind
/// differs from the source's.
pub async fn update_auth_source(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateAuthSource,
) -> Result<AuthSource, Error> {
    administer(actor, Access::Write)?;
    let name = input.name.as_deref().map(check_name).transpose()?;
    // The instance key is made (if it is not there yet) before the writer is taken: making it needs the writer.
    let key = secrets::instance_key(ctx).await?;
    let mut uow = ctx.write(actor).await?;
    let row = store::get_source(uow.tx(), input.id)
        .await?
        .ok_or(Error::NotFound)?;
    let kind = kind_of(&row)?;
    let name = name.unwrap_or_else(|| row.name.clone());
    let lower = name.to_lowercase();
    if lower != row.lower_name
        && store::get_source_by_lower_name(uow.tx(), &lower)
            .await?
            .is_some_and(|other| other.id != row.id)
    {
        return Err(Error::conflict(codes::NAME_TAKEN));
    }
    let enabled = input.enabled.unwrap_or(row.enabled);
    if row.enabled && !enabled && ctx.instance().local_passwords_disabled {
        // Local passwords are off: the last enabled source is the way in for everybody but administrators.
        let others = store::list_enabled(uow.tx(), None).await?;
        if others.iter().all(|other| other.id == row.id) {
            return Err(Error::conflict(codes::LAST_SIGN_IN_METHOD));
        }
    }
    let config_json = match &input.settings {
        Some(patch) => {
            let mut stored: Map<String, Value> =
                serde_json::from_str(&row.config).map_err(|_| Error::Internal)?;
            stored.remove("kind");
            let secret_names = kind.secret_fields();
            for (member, value) in patch {
                if member == "kind" {
                    continue;
                }
                let is_secret = secret_names.contains(&member.as_str());
                match value {
                    Value::Null if !is_secret => {
                        stored.remove(member);
                    }
                    Value::Null => {}
                    Value::String(text) if is_secret => {
                        if !text.is_empty() {
                            stored.insert(member.clone(), Value::String(secrets::seal(&key, text)?));
                        }
                    }
                    other => {
                        stored.insert(member.clone(), other.clone());
                    }
                }
            }
            // Validation reads the merged settings (a sealed secret is just text to it).
            SourceConfig::from_settings(kind, stored.clone())?.validate()?;
            let mut with_kind = stored;
            with_kind.insert("kind".to_owned(), Value::String(kind.as_str().to_owned()));
            Value::Object(with_kind).to_string()
        }
        None => row.config.clone(),
    };
    let now = uow.now();
    store::update_source(uow.tx(), row.id, &name, &lower, enabled, &config_json, now).await?;
    uow.audit(
        NewEntry::new(kinds::AUTH_SOURCE_UPDATED)
            .detail("source", row.id)
            .detail("enabled", enabled)
            .detail("settings_changed", input.settings.is_some()),
    );
    uow.commit().await?;
    ctx.auth_caches().forget(&format!("discovery:{}", row.id));
    ctx.auth_caches().forget(&format!("jwks:{}", row.id));
    get_auth_source(ctx, actor, row.id).await
}

/// Enables or disables a source. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` with [`codes::LAST_SIGN_IN_METHOD`] when
/// it would disable the last enabled source while local passwords are switched off.
pub async fn set_auth_source_enabled(
    ctx: &Ctx,
    actor: &Actor,
    id: i64,
    enabled: bool,
) -> Result<AuthSource, Error> {
    update_auth_source(
        ctx,
        actor,
        UpdateAuthSource {
            id,
            name: None,
            enabled: Some(enabled),
            settings: None,
        },
    )
    .await
}

/// Puts the sources in the given order; sources not named follow in their old order. Administrators and
/// `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `order` (`unknown`: an id that is no source).
pub async fn reorder_auth_sources(
    ctx: &Ctx,
    actor: &Actor,
    order: Vec<i64>,
) -> Result<Vec<AuthSource>, Error> {
    administer(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    let rows = store::list_sources(uow.tx()).await?;
    let known: Vec<i64> = rows.iter().map(|r| r.id).collect();
    if order.iter().any(|id| !known.contains(id)) {
        return Err(Error::invalid("order", codes::UNKNOWN));
    }
    let mut sequence: Vec<i64> = Vec::with_capacity(known.len());
    for id in order.iter().chain(known.iter()) {
        if !sequence.contains(id) {
            sequence.push(*id);
        }
    }
    for (index, id) in sequence.iter().enumerate() {
        store::set_position(uow.tx(), *id, i64::try_from(index + 1).unwrap_or(i64::MAX)).await?;
    }
    uow.audit(NewEntry::new(kinds::AUTH_SOURCE_UPDATED).detail("order", sequence));
    uow.commit().await?;
    list_auth_sources(ctx, actor).await
}

/// Deletes a source and the links of its accounts. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` with [`codes::SOURCE_IN_USE`] when
/// accounts without a password or passkey (and not administrators) could sign in only through it, and
/// [`codes::LAST_SIGN_IN_METHOD`] when local passwords are off and it is the last enabled source.
pub async fn delete_auth_source(ctx: &Ctx, actor: &Actor, id: i64) -> Result<(), Error> {
    administer(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    let row = store::get_source(uow.tx(), id).await?.ok_or(Error::NotFound)?;
    if store::count_only_through_source(uow.tx(), id).await? > 0 {
        return Err(Error::conflict(codes::SOURCE_IN_USE));
    }
    if row.enabled && ctx.instance().local_passwords_disabled {
        let enabled_now = store::list_enabled(uow.tx(), None).await?;
        if enabled_now.iter().all(|other| other.id == id) {
            return Err(Error::conflict(codes::LAST_SIGN_IN_METHOD));
        }
    }
    store::delete_source(uow.tx(), id).await?;
    uow.audit(
        NewEntry::new(kinds::AUTH_SOURCE_DELETED)
            .detail("source", id)
            .detail("name", row.name),
    );
    uow.commit().await?;
    ctx.auth_caches().forget(&format!("discovery:{id}"));
    ctx.auth_caches().forget(&format!("jwks:{id}"));
    Ok(())
}

/// Tests the connection of a source: for OpenID Connect the discovery document and the key set, for plain
/// OAuth2 that the endpoints answer. The result is stored with the source. Administrators and `System`
/// only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` with [`codes::NO_HTTP_CLIENT`].
pub async fn test_auth_source(ctx: &Ctx, actor: &Actor, id: i64) -> Result<TestOutcome, Error> {
    administer(actor, Access::Write)?;
    let row = store::get_source(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    let outcome = test::test_connection(ctx, &row).await?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    store::record_test(uow.tx(), id, outcome.ok, &outcome.message, now).await?;
    uow.audit(
        NewEntry::new(kinds::AUTH_SOURCE_TESTED)
            .detail("source", id)
            .detail("ok", outcome.ok),
    );
    uow.commit().await?;
    Ok(outcome)
}

/// Runs the synchronisation of an LDAP source now: updates the linked accounts from the directory (name,
/// address, groups, administrator flag, SSH keys) and disables those the directory no longer has (when
/// the source is set to). The result is stored with the source. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `id` (`invalid`: not an LDAP source);
/// `Conflict` with [`codes::NO_DIRECTORY_CLIENT`].
pub async fn sync_auth_source(ctx: &Ctx, actor: &Actor, id: i64) -> Result<TestOutcome, Error> {
    administer(actor, Access::Write)?;
    let row = store::get_source(ctx.store().reader(), id)
        .await?
        .ok_or(Error::NotFound)?;
    let SourceConfig::Ldap(config) = load_config(ctx, &row).await? else {
        return Err(Error::invalid("id", codes::INVALID));
    };
    ldap::run_sync(ctx, &row, &config).await
}

/// The name of the periodic job that calls [`run_due_syncs`] (E04.13).
pub const SYNC_JOB: &str = "ldap.sync";

/// Synchronises every enabled LDAP source whose synchronisation is on and due (its interval has passed
/// since the last run, or it never ran). Returns how many sources ran. The job `ldap.sync` calls it on a
/// short tick; the interval is a setting of each source.
pub async fn run_due_syncs(ctx: &Ctx) -> usize {
    let rows = match store::list_enabled(ctx.store().reader(), Some("ldap")).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "the LDAP sources could not be listed");
            return 0;
        }
    };
    let mut ran = 0;
    for row in rows {
        let Ok(SourceConfig::Ldap(config)) = load_config(ctx, &row).await else {
            continue;
        };
        if !config.sync_enabled {
            continue;
        }
        let due = match store::get_sync(ctx.store().reader(), row.id).await {
            Ok(Some(last)) => {
                ctx.now().saturating_duration_since(last.synced_at)
                    >= std::time::Duration::from_secs(config.sync_interval_secs)
            }
            Ok(None) => true,
            Err(error) => {
                tracing::warn!(%error, source = row.id, "the last synchronisation could not be read");
                false
            }
        };
        if due {
            ran += 1;
            if let Err(error) = ldap::run_sync(ctx, &row, &config).await {
                tracing::warn!(%error, source = row.id, "the LDAP synchronisation could not run");
            }
        }
    }
    ran
}

// ---- The sign-in page ----------------------------------------------------------------------------------

/// The enabled sources in order, for the buttons of the sign-in page. Everyone may ask: names and kinds
/// are public on the sign-in page anyway.
pub async fn list_sign_in_sources(ctx: &Ctx) -> Result<Vec<SignInSource>, Error> {
    let rows = store::list_enabled(ctx.store().reader(), Some("oidc")).await?;
    let mut sources = Vec::with_capacity(rows.len());
    for row in rows {
        let provider = serde_json::from_str::<Value>(&row.config)
            .ok()
            .and_then(|v| v.get("provider").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default();
        sources.push(SignInSource {
            id: row.id,
            kind: kind_of(&row)?,
            provider,
            name: row.name,
        });
    }
    Ok(sources)
}

/// Whether local passwords are switched off (site administrators may still use theirs).
pub fn local_passwords_disabled(ctx: &Ctx) -> bool {
    ctx.instance().local_passwords_disabled
}

/// Whether at least one source of a kind that can sign people in is enabled (for the instance setting).
pub(crate) async fn any_enabled(ctx: &Ctx) -> Result<bool, Error> {
    Ok(store::count_enabled(ctx.store().reader(), &["oidc", "ldap", "smtp"]).await? > 0)
}
