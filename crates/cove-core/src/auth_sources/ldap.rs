//! LDAP and Active Directory (E04.13): sign-in with the directory's password, the profile of a person, and
//! the periodic synchronisation of the accounts.
//!
//! The behaviour follows Gitea's LDAP source (MIT): the "bind DN" mode searches the person with a service
//! account and binds as the DN found; the "simple" mode binds with a DN built from a template. Nothing is
//! ported line by line; the protocol work is behind [`LdapConnector`].
//!
//! Rules that matter for security:
//! - A bind with an empty password is an *anonymous* bind, which directories accept. A sign-in with an empty
//!   password never reaches the directory.
//! - The login name is escaped before it goes into a filter (RFC 4515) or a DN (RFC 4514); it cannot change
//!   the structure of either. A search that does not find exactly one entry is a refusal (an ambiguous login
//!   would be a guess).
//! - Failures (unreachable directory, TLS errors) are a refusal for the person and a log line for the
//!   administrator; they never say which part failed to the person at the sign-in page.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use cove_store::auth_sources::{self as store, IdentityRow, SourceRow};
use cove_store::users as users_store;

use super::config::{LdapConfig, LdapMode};
use super::directory::{DirectoryError, LdapEndpoint, LdapEntry, LdapScope, LdapSearch, LdapSession};
use super::identity::{self, ExternalProfile};
use super::test::TestOutcome;
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::users::{self, UserRef, UserState};

/// The longest login name sent to a directory.
const LOGIN_MAX_LEN: usize = 256;
/// The identities handled per page of the synchronisation.
const SYNC_PAGE: i64 = 500;

// ---- Escaping -----------------------------------------------------------------------------------------------

/// Escapes a value for a filter (RFC 4515): `\`, `*`, `(`, `)` and NUL.
pub(crate) fn escape_filter_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\5c"),
            '*' => out.push_str("\\2a"),
            '(' => out.push_str("\\28"),
            ')' => out.push_str("\\29"),
            '\0' => out.push_str("\\00"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes a value for a DN (RFC 4514).
pub(crate) fn escape_dn_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    let last = value.chars().count().saturating_sub(1);
    for (index, c) in value.chars().enumerate() {
        match c {
            ',' | '+' | '"' | '\\' | '<' | '>' | ';' | '=' => {
                out.push('\\');
                out.push(c);
            }
            '\0' => out.push_str("\\00"),
            ' ' | '#' if index == 0 => {
                out.push('\\');
                out.push(c);
            }
            ' ' if index == last => out.push_str("\\ "),
            other => out.push(other),
        }
    }
    out
}

/// `template` with every `%s` replaced by `value` (already escaped).
fn expand(template: &str, value: &str) -> String {
    template.replace("%s", value)
}

fn nonempty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

// ---- Connecting ---------------------------------------------------------------------------------------------

fn endpoint(config: &LdapConfig) -> LdapEndpoint {
    LdapEndpoint {
        host: config.host.trim().to_owned(),
        port: config.effective_port(),
        security: config.security,
        skip_verify: config.skip_verify,
        ca_certificate: nonempty(&config.ca_certificate).map(str::to_owned),
        timeout: Duration::from_secs(config.timeout_secs.max(1)),
    }
}

async fn connect(ctx: &Ctx, config: &LdapConfig) -> Result<Box<dyn LdapSession>, DirectoryError> {
    let connector = ctx
        .ldap()
        .ok_or_else(|| DirectoryError("the instance has no LDAP client".into()))?;
    connector.connect(&endpoint(config)).await
}

/// Binds as the service account when one is configured (DN and password); otherwise stays anonymous.
/// `Ok(false)`: the directory refused the account.
async fn service_bind(session: &mut dyn LdapSession, config: &LdapConfig) -> Result<bool, DirectoryError> {
    match (nonempty(&config.bind_dn), config.bind_password.as_deref()) {
        (Some(dn), Some(password)) if !password.is_empty() => session.bind(dn, password).await,
        _ => Ok(true),
    }
}

fn has_service_account(config: &LdapConfig) -> bool {
    nonempty(&config.bind_dn).is_some() && config.bind_password.as_deref().is_some_and(|p| !p.is_empty())
}

/// The attributes the profile needs.
fn user_attributes(config: &LdapConfig) -> Vec<String> {
    let mut names = vec![
        config.attr_unique_id.clone(),
        config.attr_username.clone(),
        config.attr_full_name.clone(),
        config.attr_email.clone(),
    ];
    names.extend(nonempty(&config.attr_ssh_keys).map(str::to_owned));
    names.extend(nonempty(&config.attr_avatar).map(str::to_owned));
    if !config.group_user_attribute.eq_ignore_ascii_case("dn") {
        names.push(config.group_user_attribute.clone());
    }
    let mut seen = HashSet::new();
    names.retain(|n| seen.insert(n.to_ascii_lowercase()));
    names
}

// ---- The person ---------------------------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// The stable identifier of an entry: the unique id attribute (text, or binary as hex), else the DN.
fn subject_of(config: &LdapConfig, entry: &LdapEntry) -> String {
    if let Some(text) = entry.first(&config.attr_unique_id) {
        return text.to_owned();
    }
    if let Some(bytes) = entry.first_binary(&config.attr_unique_id) {
        return hex(bytes);
    }
    entry.dn.to_lowercase()
}

/// The value of the person that group members are listed by.
fn group_user_value(config: &LdapConfig, entry: &LdapEntry) -> Option<String> {
    if config.group_user_attribute.eq_ignore_ascii_case("dn") {
        Some(entry.dn.clone())
    } else {
        entry.first(&config.group_user_attribute).map(str::to_owned)
    }
}

fn profile_of(
    config: &LdapConfig,
    entry: &LdapEntry,
    login: &str,
    groups: Vec<String>,
    is_admin: Option<bool>,
) -> ExternalProfile {
    let email = entry.first(&config.attr_email).map(|e| e.trim().to_owned());
    ExternalProfile {
        subject: subject_of(config, entry),
        username: Some(entry.first(&config.attr_username).unwrap_or(login).to_owned()),
        // A directory entry's address counts as verified: the directory is the administrators' own.
        email_verified: email.as_ref().map(|_| true),
        email,
        display_name: entry.first(&config.attr_full_name).map(str::to_owned),
        picture: None,
        groups,
        is_admin,
        avatar: nonempty(&config.attr_avatar)
            .and_then(|attr| entry.first_binary(attr))
            .map(<[u8]>::to_vec),
        ssh_keys: nonempty(&config.attr_ssh_keys).map(|attr| {
            entry
                .values(attr)
                .iter()
                .map(|k| k.trim().to_owned())
                .filter(|k| !k.is_empty())
                .collect()
        }),
    }
}

/// Whether the entry at `dn` matches `filter` (a search of the entry itself).
async fn matches(
    session: &mut dyn LdapSession,
    dn: &str,
    filter: &str,
    login: &str,
) -> Result<bool, DirectoryError> {
    let mut search = LdapSearch::new(
        dn,
        LdapScope::Base,
        expand(filter, &escape_filter_value(login)),
        vec!["1.1".to_owned()],
    );
    search.size_limit = 1;
    Ok(!session.search(&search).await?.is_empty())
}

/// The groups the person is in: the DN and the `cn` of each group that lists them as a member.
async fn groups_of(
    session: &mut dyn LdapSession,
    config: &LdapConfig,
    entry: &LdapEntry,
) -> Result<Vec<String>, DirectoryError> {
    let (Some(base), Some(value)) = (nonempty(&config.group_base), group_user_value(config, entry)) else {
        return Ok(Vec::new());
    };
    let selector = nonempty(&config.group_filter).unwrap_or("(objectClass=*)");
    let filter = format!(
        "(&{selector}({}={}))",
        config.group_member_attribute,
        escape_filter_value(&value)
    );
    let search = LdapSearch::new(base, LdapScope::Subtree, filter, vec!["cn".to_owned()]);
    let mut groups = Vec::new();
    for group in session.search(&search).await? {
        groups.extend(group.values("cn").iter().cloned());
        groups.push(group.dn);
    }
    Ok(groups)
}

// ---- Sign-in ------------------------------------------------------------------------------------------------

/// Checks `login` and `password` at the directory. `Ok(None)`: the person is not accepted (unknown,
/// outside the filter, restricted, wrong password); an error is a directory that does not work.
async fn authenticate_in(
    ctx: &Ctx,
    config: &LdapConfig,
    login: &str,
    password: &str,
) -> Result<Option<ExternalProfile>, DirectoryError> {
    let mut session = connect(ctx, config).await?;
    let session = session.as_mut();
    let attributes = user_attributes(config);
    let escaped = escape_filter_value(login);
    let (dn, entry) = match config.mode {
        LdapMode::BindDn => {
            if !service_bind(session, config).await? {
                return Err(DirectoryError("the service account was refused".into()));
            }
            let (Some(base), Some(filter)) = (nonempty(&config.user_base), nonempty(&config.user_filter))
            else {
                return Err(DirectoryError("the user base or filter is not set".into()));
            };
            let mut search = LdapSearch::new(base, LdapScope::Subtree, expand(filter, &escaped), attributes);
            search.size_limit = 2;
            let mut found = session.search(&search).await?;
            if found.len() != 1 {
                if found.len() > 1 {
                    tracing::warn!("the LDAP user filter finds several entries for one login; refused");
                }
                return Ok(None);
            }
            let entry = found.remove(0);
            if !session.bind(&entry.dn, password).await? {
                return Ok(None);
            }
            (entry.dn.clone(), entry)
        }
        LdapMode::Simple => {
            let Some(template) = nonempty(&config.user_dn_template) else {
                return Err(DirectoryError("the DN template is not set".into()));
            };
            let dn = expand(template, &escape_dn_value(login));
            if !session.bind(&dn, password).await? {
                return Ok(None);
            }
            let filter = nonempty(&config.user_filter)
                .map_or_else(|| "(objectClass=*)".to_owned(), |f| expand(f, &escaped));
            let mut search = LdapSearch::new(dn.clone(), LdapScope::Base, filter, attributes);
            search.size_limit = 2;
            let mut found = session.search(&search).await?;
            if found.len() != 1 {
                // Outside the filter (or the person cannot read their own entry).
                return Ok(None);
            }
            (dn, found.remove(0))
        }
    };
    // The checks that follow need rights the person may lack: back to the service account when there is one.
    if has_service_account(config) && !service_bind(session, config).await? {
        return Err(DirectoryError("the service account was refused".into()));
    }
    if let Some(filter) = nonempty(&config.restricted_filter)
        && matches(session, &dn, filter, login).await?
    {
        return Ok(None);
    }
    let is_admin = match nonempty(&config.admin_filter) {
        Some(filter) => Some(matches(session, &dn, filter, login).await?),
        None => None,
    };
    let groups = groups_of(session, config, &entry).await?;
    Ok(Some(profile_of(config, &entry, login, groups, is_admin)))
}

/// The sign-in of the password form against one LDAP source.
pub(crate) async fn authenticate(
    ctx: &Ctx,
    row: &SourceRow,
    config: &LdapConfig,
    login: &str,
    password: &str,
) -> Option<ExternalProfile> {
    let login = login.trim();
    // An empty password would be an anonymous bind, which directories accept.
    if login.is_empty()
        || password.is_empty()
        || login.len() > LOGIN_MAX_LEN
        || login.chars().any(char::is_control)
    {
        return None;
    }
    let overall = Duration::from_secs(config.timeout_secs.max(1) * 6);
    match tokio::time::timeout(overall, authenticate_in(ctx, config, login, password)).await {
        Ok(Ok(profile)) => profile,
        Ok(Err(error)) => {
            tracing::warn!(source = row.id, %error, "the LDAP source could not check a sign-in");
            None
        }
        Err(_) => {
            tracing::warn!(source = row.id, "the LDAP source took too long for a sign-in");
            None
        }
    }
}

// ---- Test connection ----------------------------------------------------------------------------------------

async fn test_in(ctx: &Ctx, config: &LdapConfig) -> Result<TestOutcome, DirectoryError> {
    let mut session = connect(ctx, config).await?;
    let session = session.as_mut();
    let secured = match config.security {
        super::config::LdapSecurity::None => "without encryption",
        super::config::LdapSecurity::StartTls => "with StartTLS",
        super::config::LdapSecurity::Ldaps => "with LDAPS",
    };
    if !service_bind(session, config).await? {
        return Ok(TestOutcome {
            ok: false,
            message: "The directory refused the bind DN and password.".into(),
        });
    }
    let bound = if has_service_account(config) {
        "bound as the service account"
    } else {
        "no service account (anonymous searches)"
    };
    let Some(base) = nonempty(&config.user_base) else {
        return Ok(TestOutcome {
            ok: true,
            message: format!("Connected {secured}, {bound}. Simple mode: no user search to run."),
        });
    };
    let filter =
        nonempty(&config.user_filter).map_or_else(|| "(objectClass=*)".to_owned(), |f| expand(f, "*"));
    let mut search = LdapSearch::new(
        base,
        LdapScope::Subtree,
        filter,
        vec![config.attr_username.clone()],
    );
    search.size_limit = 1;
    if session.search(&search).await?.is_empty() {
        return Ok(TestOutcome {
            ok: false,
            message: format!(
                "Connected {secured}, {bound}, but the user search found no entry: check the user base and filter."
            ),
        });
    }
    if let Some(group_base) = nonempty(&config.group_base) {
        let selector = nonempty(&config.group_filter).unwrap_or("(objectClass=*)");
        let mut search = LdapSearch::new(group_base, LdapScope::Subtree, selector, vec!["cn".to_owned()]);
        search.size_limit = 1;
        session.search(&search).await?;
    }
    Ok(TestOutcome {
        ok: true,
        message: format!("Connected {secured}, {bound}; the user search finds entries."),
    })
}

/// The connection test of an LDAP source: connect, bind, run the user search (and the group search).
pub(crate) async fn test(ctx: &Ctx, config: &LdapConfig) -> Result<TestOutcome, Error> {
    if ctx.ldap().is_none() {
        return Err(Error::conflict(crate::error::codes::NO_DIRECTORY_CLIENT));
    }
    let overall = Duration::from_secs(config.timeout_secs.max(1) * 6);
    Ok(match tokio::time::timeout(overall, test_in(ctx, config)).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => TestOutcome {
            ok: false,
            message: format!("The directory does not work: {error}."),
        },
        Err(_) => TestOutcome {
            ok: false,
            message: "The directory took too long to answer.".into(),
        },
    })
}

// ---- Synchronisation ----------------------------------------------------------------------------------------

/// Everything the directory knows about the people of a source.
struct Directory {
    people: HashMap<String, (LdapEntry, ExternalProfile)>,
}

fn normalise_dn(dn: &str) -> String {
    dn.split(',')
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(",")
        .to_lowercase()
}

async fn read_directory(ctx: &Ctx, config: &LdapConfig) -> Result<Directory, DirectoryError> {
    let mut session = connect(ctx, config).await?;
    let session = session.as_mut();
    if !service_bind(session, config).await? {
        return Err(DirectoryError("the service account was refused".into()));
    }
    let (Some(base), Some(filter)) = (nonempty(&config.user_base), nonempty(&config.user_filter)) else {
        return Err(DirectoryError("the user base or filter is not set".into()));
    };
    let all = expand(filter, "*");
    let list = LdapSearch::new(base, LdapScope::Subtree, all.clone(), user_attributes(config));
    let entries = session.search(&list).await?;

    let dn_set = |filter: String| LdapSearch::new(base, LdapScope::Subtree, filter, vec!["1.1".to_owned()]);
    let mut restricted = HashSet::new();
    if let Some(extra) = nonempty(&config.restricted_filter) {
        let found = session
            .search(&dn_set(format!("(&{all}{})", expand(extra, "*"))))
            .await?;
        restricted.extend(found.iter().map(|e| normalise_dn(&e.dn)));
    }
    let mut admins = None;
    if let Some(extra) = nonempty(&config.admin_filter) {
        let found = session
            .search(&dn_set(format!("(&{all}{})", expand(extra, "*"))))
            .await?;
        admins = Some(found.iter().map(|e| normalise_dn(&e.dn)).collect::<HashSet<_>>());
    }
    // All groups at once; the members are matched here (a search per person would be thousands of searches).
    let mut groups: Vec<LdapEntry> = Vec::new();
    if let Some(group_base) = nonempty(&config.group_base) {
        let selector = nonempty(&config.group_filter).unwrap_or("(objectClass=*)");
        let search = LdapSearch::new(
            group_base,
            LdapScope::Subtree,
            selector,
            vec!["cn".to_owned(), config.group_member_attribute.clone()],
        );
        groups = session.search(&search).await?;
    }
    let dn_is_member_value = config.group_user_attribute.eq_ignore_ascii_case("dn");
    let mut people = HashMap::new();
    for entry in entries {
        let dn = normalise_dn(&entry.dn);
        if restricted.contains(&dn) {
            continue;
        }
        let mut member_of = Vec::new();
        if let Some(value) = group_user_value(config, &entry) {
            for group in &groups {
                let listed = group.values(&config.group_member_attribute).iter().any(|m| {
                    if dn_is_member_value {
                        normalise_dn(m) == normalise_dn(&value)
                    } else {
                        m.eq_ignore_ascii_case(&value)
                    }
                });
                if listed {
                    member_of.extend(group.values("cn").iter().cloned());
                    member_of.push(group.dn.clone());
                }
            }
        }
        let is_admin = admins.as_ref().map(|set| set.contains(&dn));
        let login = entry.first(&config.attr_username).unwrap_or_default().to_owned();
        let profile = profile_of(config, &entry, &login, member_of, is_admin);
        people.insert(profile.subject.clone(), (entry, profile));
    }
    Ok(Directory { people })
}

/// What a synchronisation did.
#[derive(Default)]
struct Counts {
    updated: usize,
    disabled: usize,
    enabled: usize,
}

async fn sync_identity(
    ctx: &Ctx,
    row: &SourceRow,
    config: &LdapConfig,
    directory: &Directory,
    identity: &IdentityRow,
    counts: &mut Counts,
) -> Result<(), Error> {
    let system = Actor::System;
    let reader = ctx.store().reader();
    let Some(user) = users_store::get(reader, identity.user_id).await? else {
        return Ok(());
    };
    let state = UserState::from_db(&user.state)?;
    match directory.people.get(&identity.subject) {
        Some((_, profile)) => {
            if state == UserState::Disabled && store::is_sync_disabled(reader, user.id, row.id).await? {
                users::enable_user(ctx, &system, UserRef::Id(user.id)).await?;
                let mut uow = ctx.write(&system).await?;
                store::take_sync_disabled(uow.tx(), user.id, row.id).await?;
                uow.commit().await?;
                counts.enabled += 1;
            }
            // The attributes: name and address follow the directory.
            let mut change = users::UpdateUser::of(user.id);
            if let Some(name) = profile.display_name.as_deref()
                && name != user.display_name
            {
                change.display_name = Some(name.chars().take(users::DISPLAY_NAME_MAX_LEN).collect());
            }
            if let Some(email) = profile.email.as_deref()
                && !email.is_empty()
                && !email.eq_ignore_ascii_case(&user.email)
            {
                change.email = Some(email.to_owned());
            }
            if change.display_name.is_some() || change.email.is_some() {
                match users::update_user(ctx, &system, change).await {
                    Ok(_) => counts.updated += 1,
                    Err(error) => {
                        tracing::warn!(%error, user = %user.id, "a person's attributes could not follow the directory");
                    }
                }
            }
            let mut uow = ctx.write(&system).await?;
            store::update_identity_attributes(
                uow.tx(),
                identity.id,
                profile.username.as_deref().unwrap_or_default(),
                profile.email.as_deref().unwrap_or_default(),
            )
            .await?;
            uow.commit().await?;
            identity::sync_account(ctx, user.id, row.id, &config.policy, profile).await;
        }
        None if config.sync_disable_missing && state == UserState::Active => {
            match users::disable_user(ctx, &system, UserRef::Id(user.id)).await {
                Ok(_) => {
                    let mut uow = ctx.write(&system).await?;
                    let now = uow.now();
                    store::mark_sync_disabled(uow.tx(), user.id, row.id, now).await?;
                    uow.commit().await?;
                    counts.disabled += 1;
                }
                Err(error) => {
                    tracing::warn!(%error, user = %user.id, "an account the directory no longer has could not be disabled");
                }
            }
        }
        None => {}
    }
    Ok(())
}

/// Synchronises the accounts linked to one LDAP source with the directory.
///
/// Safety: when the directory returns no person at all while accounts are linked, nothing is disabled (an
/// empty answer is far more likely a wrong filter or a broken directory than the end of the company).
async fn synchronise(ctx: &Ctx, row: &SourceRow, config: &LdapConfig) -> Result<String, String> {
    if nonempty(&config.bind_dn).is_none() && config.mode == LdapMode::Simple {
        return Err("synchronisation needs the service account (bind DN)".into());
    }
    let overall = Duration::from_secs(config.timeout_secs.max(1) * 30);
    let directory = match tokio::time::timeout(overall, read_directory(ctx, config)).await {
        Ok(Ok(directory)) => directory,
        Ok(Err(error)) => return Err(format!("the directory could not be read: {error}")),
        Err(_) => return Err("the directory took too long".into()),
    };
    let mut counts = Counts::default();
    let mut after = 0;
    let mut seen = 0_usize;
    loop {
        let page = store::list_identities_of_source(ctx.store().reader(), row.id, after, SYNC_PAGE)
            .await
            .map_err(|e| e.to_string())?;
        let Some(last) = page.last() else { break };
        after = last.id;
        if directory.people.is_empty() {
            return Err("the user search returned no person; nobody was changed".into());
        }
        for identity in &page {
            seen += 1;
            if let Err(error) = sync_identity(ctx, row, config, &directory, identity, &mut counts).await {
                tracing::warn!(%error, source = row.id, "an account could not be synchronised");
            }
        }
    }
    Ok(format!(
        "{seen} linked account(s) checked, {} updated, {} disabled, {} enabled again.",
        counts.updated, counts.disabled, counts.enabled
    ))
}

/// Runs the synchronisation of a source now and records the result.
pub(crate) async fn run_sync(ctx: &Ctx, row: &SourceRow, config: &LdapConfig) -> Result<TestOutcome, Error> {
    if ctx.ldap().is_none() {
        return Err(Error::conflict(crate::error::codes::NO_DIRECTORY_CLIENT));
    }
    let (ok, message) = match synchronise(ctx, row, config).await {
        Ok(message) => (true, message),
        Err(message) => (false, message),
    };
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    store::record_sync(uow.tx(), row.id, ok, &message, now).await?;
    uow.commit().await?;
    if !ok {
        tracing::warn!(source = row.id, %message, "the LDAP synchronisation failed");
    }
    Ok(TestOutcome { ok, message })
}
