//! The typed settings of the authentication sources.
//!
//! A source's settings are a [`SourceConfig`]: one variant per kind, serialised as JSON into
//! `auth_sources.config` (with a `kind` tag). Secret members are listed by [`SourceKind::secret_fields`];
//! the services seal them before storing and leave them out of every view.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::error::{Error, FieldError, codes};

/// The longest source name.
pub const NAME_MAX_LEN: usize = 64;
/// The most group mappings of a source.
pub const GROUP_MAPPINGS_MAX: usize = 200;

/// What kind of source it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// OpenID Connect and OAuth2 providers (E04.12).
    Oidc,
    /// LDAP and Active Directory (E04.13).
    Ldap,
    /// Authenticating against an SMTP server (E04.16).
    Smtp,
}

impl SourceKind {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oidc => "oidc",
            Self::Ldap => "ldap",
            Self::Smtp => "smtp",
        }
    }

    /// Parses the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "oidc" => Some(Self::Oidc),
            "ldap" => Some(Self::Ldap),
            "smtp" => Some(Self::Smtp),
            _ => None,
        }
    }

    /// Whether people type a login and a password that the source checks (LDAP, SMTP), as opposed to a
    /// redirect to the provider (OpenID Connect).
    pub fn is_password_based(self) -> bool {
        matches!(self, Self::Ldap | Self::Smtp)
    }

    /// The members of the kind's settings that are secrets: sealed in the database, never shown.
    pub fn secret_fields(self) -> &'static [&'static str] {
        match self {
            Self::Oidc => &["client_secret"],
            Self::Ldap => &["bind_password"],
            Self::Smtp => &[],
        }
    }
}

/// The settings of a source, by kind.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
// A source is built once per request, so the size of the variants is no cost.
#[allow(clippy::large_enum_variant)]
pub enum SourceConfig {
    /// An OpenID Connect or OAuth2 provider.
    Oidc(OidcConfig),
    /// An LDAP or Active Directory directory.
    Ldap(LdapConfig),
    /// An SMTP server whose `AUTH` checks the password.
    Smtp(SmtpConfig),
}

/// How the connection to the directory is secured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LdapSecurity {
    /// Plain `ldap://` without encryption: passwords cross the network in clear. Only for a trusted link.
    None,
    /// `ldap://` upgraded with the StartTLS operation (port 389); refused when the server does not offer it.
    #[default]
    StartTls,
    /// `ldaps://`, TLS from the first byte (port 636).
    Ldaps,
}

impl LdapSecurity {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::StartTls => "starttls",
            Self::Ldaps => "ldaps",
        }
    }

    /// The port the mode usually uses.
    pub fn default_port(self) -> u16 {
        match self {
            Self::Ldaps => 636,
            Self::None | Self::StartTls => 389,
        }
    }
}

/// How the password of a person is checked at the directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LdapMode {
    /// Bind with the service account (or anonymously), search the person with the user filter, then bind as
    /// the DN found.
    #[default]
    BindDn,
    /// Build the DN from `user_dn_template` and bind with it; no service account is needed to sign in.
    Simple,
}

impl LdapMode {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BindDn => "bind_dn",
            Self::Simple => "simple",
        }
    }
}

/// The most seconds a directory operation may take.
pub const LDAP_TIMEOUT_MAX_SECS: u64 = 120;
/// The shortest interval of the synchronisation job.
pub const LDAP_SYNC_INTERVAL_MIN_SECS: u64 = 60;

fn ldap_user_filter() -> Option<String> {
    Some("(&(objectClass=inetOrgPerson)(uid=%s))".to_owned())
}
fn ldap_timeout() -> u64 {
    10
}
fn ldap_sync_interval() -> u64 {
    3600
}
fn ldap_attr_username() -> String {
    "uid".to_owned()
}
fn ldap_attr_email() -> String {
    "mail".to_owned()
}
fn ldap_attr_name() -> String {
    "cn".to_owned()
}
fn ldap_attr_unique() -> String {
    "entryUUID".to_owned()
}
fn ldap_member_attribute() -> String {
    "member".to_owned()
}
fn ldap_group_user_attribute() -> String {
    "dn".to_owned()
}

/// The settings of an LDAP or Active Directory source (E04.13). In every filter and in the DN template the
/// login name the person typed replaces `%s` (escaped as RFC 4515 and RFC 4514 ask: a login cannot change
/// the filter).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct LdapConfig {
    /// Host name or address of the directory (the name its certificate must have).
    pub host: String,
    /// Port; 0 takes the usual one of `security` (389, 636 for LDAPS).
    #[serde(default)]
    pub port: u16,
    /// How the connection is secured (default StartTLS).
    #[serde(default)]
    pub security: LdapSecurity,
    /// Accept a certificate that does not verify. Discouraged: it removes the protection TLS gives against a
    /// man in the middle. Prefer `ca_certificate`.
    #[serde(default)]
    pub skip_verify: bool,
    /// An additional trusted certificate authority (PEM) for the directory's certificate, besides the
    /// system's trust store.
    #[serde(default)]
    pub ca_certificate: Option<String>,
    /// How passwords are checked (default `bind_dn`).
    #[serde(default)]
    pub mode: LdapMode,
    /// The DN of the service account that searches the directory (`bind_dn` mode, user synchronisation, group
    /// search). Empty: searches are made anonymously.
    #[serde(default)]
    pub bind_dn: Option<String>,
    /// The service account's password. `None` on an update keeps the stored one; views never show it.
    #[serde(default)]
    pub bind_password: Option<String>,
    /// Where people are searched (`bind_dn` mode and synchronisation).
    #[serde(default)]
    pub user_base: Option<String>,
    /// The filter that finds one person by the login name (`%s`). Default
    /// `(&(objectClass=inetOrgPerson)(uid=%s))`; Active Directory typically
    /// `(&(objectCategory=person)(objectClass=user)(sAMAccountName=%s))`.
    #[serde(default = "ldap_user_filter")]
    pub user_filter: Option<String>,
    /// `simple` mode: the DN to bind with, for example `uid=%s,ou=people,dc=example,dc=org`.
    #[serde(default)]
    pub user_dn_template: Option<String>,
    /// People matching this filter are site administrators (checked at every sign-in and synchronisation,
    /// against the person's entry); others lose the flag (never the last administrator). Empty: the flag is
    /// left alone (unless the policy's `admin_group` is set).
    #[serde(default)]
    pub admin_filter: Option<String>,
    /// People matching this filter are refused. Cove has no restricted accounts, so this keeps them out
    /// altogether, even though the user filter finds them.
    #[serde(default)]
    pub restricted_filter: Option<String>,
    /// The attribute with the user name (default `uid`).
    #[serde(default = "ldap_attr_username")]
    pub attr_username: String,
    /// The attribute with the full name (default `cn`).
    #[serde(default = "ldap_attr_name")]
    pub attr_full_name: String,
    /// The attribute with the e-mail address (default `mail`).
    #[serde(default = "ldap_attr_email")]
    pub attr_email: String,
    /// The attribute with the person's SSH public keys, one per value. Empty: keys are not synchronised.
    #[serde(default)]
    pub attr_ssh_keys: Option<String>,
    /// The attribute with the person's picture (a JPEG or PNG, as `jpegPhoto`); used with `sync_avatar`.
    #[serde(default)]
    pub attr_avatar: Option<String>,
    /// The attribute that identifies the entry for good, even when the user name or DN changes (default
    /// `entryUUID`; Active Directory `objectGUID`). An entry without it is identified by its DN.
    #[serde(default = "ldap_attr_unique")]
    pub attr_unique_id: String,
    /// Where groups are searched; empty: no group synchronisation.
    #[serde(default)]
    pub group_base: Option<String>,
    /// A filter that selects the groups to look at (default `(objectClass=*)`).
    #[serde(default)]
    pub group_filter: Option<String>,
    /// The group attribute listing the members (default `member`).
    #[serde(default = "ldap_member_attribute")]
    pub group_member_attribute: String,
    /// The attribute of the person that the member attribute holds: `dn` (default) or for example `uid` for
    /// `memberUid`.
    #[serde(default = "ldap_group_user_attribute")]
    pub group_user_attribute: String,
    /// Connecting and every operation take at most this many seconds (default 10).
    #[serde(default = "ldap_timeout")]
    pub timeout_secs: u64,
    /// Synchronise the accounts of the source periodically (job `ldap.sync`).
    #[serde(default)]
    pub sync_enabled: bool,
    /// Seconds between two synchronisations (default 3600, at least 60). Needs the service account.
    #[serde(default = "ldap_sync_interval")]
    pub sync_interval_secs: u64,
    /// The synchronisation disables the accounts whose person is no longer found (or matches the
    /// restricted filter) and enables them again when they return (default on).
    #[serde(default = "yes")]
    pub sync_disable_missing: bool,
    /// Registration, group mapping and the like (`require_verified_email` does not matter: a directory
    /// entry counts as verified).
    #[serde(flatten)]
    pub policy: SignInPolicy,
}

impl std::fmt::Debug for LdapConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LdapConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("mode", &self.mode)
            .field("bind_dn", &self.bind_dn)
            .field("bind_password", &self.bind_password.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

impl LdapConfig {
    /// Minimal settings for a directory at `host`, in `bind_dn` mode with the default filter.
    pub fn new(host: impl Into<String>, user_base: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port: 0,
            security: LdapSecurity::default(),
            skip_verify: false,
            ca_certificate: None,
            mode: LdapMode::BindDn,
            bind_dn: None,
            bind_password: None,
            user_base: Some(user_base.into()),
            user_filter: ldap_user_filter(),
            user_dn_template: None,
            admin_filter: None,
            restricted_filter: None,
            attr_username: ldap_attr_username(),
            attr_full_name: ldap_attr_name(),
            attr_email: ldap_attr_email(),
            attr_ssh_keys: None,
            attr_avatar: None,
            attr_unique_id: ldap_attr_unique(),
            group_base: None,
            group_filter: None,
            group_member_attribute: ldap_member_attribute(),
            group_user_attribute: ldap_group_user_attribute(),
            timeout_secs: ldap_timeout(),
            sync_enabled: false,
            sync_interval_secs: ldap_sync_interval(),
            sync_disable_missing: true,
            policy: SignInPolicy::default(),
        }
    }

    /// The port to connect to.
    pub fn effective_port(&self) -> u16 {
        if self.port == 0 {
            self.security.default_port()
        } else {
            self.port
        }
    }

    fn validate(&self, fields: &mut Vec<FieldError>) {
        let mut bad = |field: &'static str, code: &'static str| fields.push(FieldError::new(field, code));
        let given = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
        if self.host.trim().is_empty() {
            bad("host", codes::REQUIRED);
        } else if self.host.len() > 253 || self.host.chars().any(|c| c.is_whitespace() || c == '/') {
            bad("host", codes::INVALID);
        }
        for (field, value) in [
            ("bind_dn", &self.bind_dn),
            ("user_base", &self.user_base),
            ("user_filter", &self.user_filter),
            ("user_dn_template", &self.user_dn_template),
            ("admin_filter", &self.admin_filter),
            ("restricted_filter", &self.restricted_filter),
            ("attr_ssh_keys", &self.attr_ssh_keys),
            ("group_base", &self.group_base),
            ("group_filter", &self.group_filter),
        ] {
            if value.as_deref().is_some_and(|v| v.len() > 2000) {
                bad(field, codes::TOO_LONG);
            }
        }
        for (field, filter) in [
            ("user_filter", &self.user_filter),
            ("admin_filter", &self.admin_filter),
            ("restricted_filter", &self.restricted_filter),
            ("group_filter", &self.group_filter),
        ] {
            if given(filter) && !filter_is_balanced(filter.as_deref().unwrap_or_default()) {
                bad(field, codes::INVALID);
            }
        }
        for (field, value) in [
            ("attr_username", &self.attr_username),
            ("attr_full_name", &self.attr_full_name),
            ("attr_email", &self.attr_email),
            ("attr_unique_id", &self.attr_unique_id),
            ("group_member_attribute", &self.group_member_attribute),
            ("group_user_attribute", &self.group_user_attribute),
        ] {
            if !attribute_name_ok(value) {
                bad(field, codes::INVALID);
            }
        }
        for (field, value) in [
            ("attr_ssh_keys", &self.attr_ssh_keys),
            ("attr_avatar", &self.attr_avatar),
        ] {
            if given(value) && !attribute_name_ok(value.as_deref().unwrap_or_default()) {
                bad(field, codes::INVALID);
            }
        }
        match self.mode {
            LdapMode::BindDn => {
                if !given(&self.user_base) {
                    bad("user_base", codes::REQUIRED);
                }
                match self.user_filter.as_deref() {
                    Some(f) if !f.trim().is_empty() && f.contains("%s") => {}
                    Some(f) if !f.trim().is_empty() => bad("user_filter", codes::INVALID),
                    _ => bad("user_filter", codes::REQUIRED),
                }
            }
            LdapMode::Simple => match self.user_dn_template.as_deref() {
                Some(t) if !t.trim().is_empty() && t.contains("%s") => {}
                Some(t) if !t.trim().is_empty() => bad("user_dn_template", codes::INVALID),
                _ => bad("user_dn_template", codes::REQUIRED),
            },
        }
        if self.bind_password.as_deref().is_some_and(|p| !p.is_empty()) && !given(&self.bind_dn) {
            bad("bind_dn", codes::REQUIRED);
        }
        if self.timeout_secs == 0 || self.timeout_secs > LDAP_TIMEOUT_MAX_SECS {
            bad("timeout_secs", codes::INVALID);
        }
        if self.sync_interval_secs < LDAP_SYNC_INTERVAL_MIN_SECS {
            bad("sync_interval_secs", codes::INVALID);
        }
        if self.sync_enabled && !given(&self.user_base) {
            bad("user_base", codes::REQUIRED);
        }
        if self.sync_enabled && !given(&self.user_filter) {
            bad("user_filter", codes::REQUIRED);
        }
        if let Some(pem) = self.ca_certificate.as_deref().filter(|p| !p.trim().is_empty())
            && (!pem.contains("-----BEGIN CERTIFICATE-----") || pem.len() > 64 * 1024)
        {
            bad("ca_certificate", codes::INVALID);
        }
        self.policy.validate(fields);
    }
}

/// Whether `value` is an attribute description (`uid`, `mail;lang-de`, `dn`): letters, digits, `-`, `;`, `.`.
pub(crate) fn attribute_name_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ';' | '.' | '_'))
}

/// A cheap check of the filter's parentheses (the directory does the real parsing; a refusal there is
/// reported by the connection test).
pub(crate) fn filter_is_balanced(filter: &str) -> bool {
    let mut depth = 0_i32;
    let mut escaped = false;
    for c in filter.trim().chars() {
        match c {
            '\\' if !escaped => {
                escaped = true;
                continue;
            }
            '(' if !escaped => depth += 1,
            ')' if !escaped => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
        escaped = false;
    }
    depth == 0 && filter.trim().starts_with('(')
}

/// The settings of an SMTP source (E04.16).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct SmtpConfig {
    /// The SMTP server's host name.
    pub host: String,
    /// Port; 0 takes the usual one of `security` (587, 465 for TLS, 25).
    #[serde(default)]
    pub port: u16,
    /// How the connection is secured (default STARTTLS).
    #[serde(default)]
    pub security: SmtpSecurity,
    /// Accept a certificate that does not verify. Discouraged.
    #[serde(default)]
    pub skip_verify: bool,
    /// The login must be an e-mail address in one of these domains (case-insensitive, without `@`). Empty:
    /// every domain is refused, so a source has to name the domains it answers for.
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// Registration of new accounts and the other rules (`require_verified_email` does not matter: a
    /// working mailbox counts as verified).
    #[serde(flatten)]
    pub policy: SignInPolicy,
}

/// How the connection to the SMTP server is secured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmtpSecurity {
    /// `STARTTLS` (port 587); refused when the server does not offer it.
    #[default]
    StartTls,
    /// TLS from the first byte (port 465).
    Tls,
    /// No encryption: passwords cross the network in clear. Only for a trusted link.
    None,
}

impl SmtpSecurity {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StartTls => "start_tls",
            Self::Tls => "tls",
            Self::None => "none",
        }
    }
}

impl std::fmt::Debug for SmtpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SmtpConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .finish_non_exhaustive()
    }
}

impl SmtpConfig {
    /// Minimal settings for the server at `host` answering for `domains`.
    pub fn new(host: impl Into<String>, domains: Vec<String>) -> Self {
        Self {
            host: host.into(),
            port: 0,
            security: SmtpSecurity::default(),
            skip_verify: false,
            allowed_domains: domains,
            policy: SignInPolicy::default(),
        }
    }

    fn validate(&self, fields: &mut Vec<FieldError>) {
        let mut bad = |field: &'static str, code: &'static str| fields.push(FieldError::new(field, code));
        if self.host.trim().is_empty() {
            bad("host", codes::REQUIRED);
        } else if self.host.len() > 253 || self.host.chars().any(|c| c.is_whitespace() || c == '/') {
            bad("host", codes::INVALID);
        }
        if self.allowed_domains.is_empty() {
            bad("allowed_domains", codes::REQUIRED);
        } else if self.allowed_domains.len() > 100
            || self.allowed_domains.iter().any(|d| {
                let d = d.trim();
                d.is_empty()
                    || d.len() > 253
                    || d.contains('@')
                    || d.chars().any(|c| c.is_whitespace() || c.is_control())
            })
        {
            bad("allowed_domains", codes::INVALID);
        }
        self.policy.validate(fields);
    }

    /// The domain of `login` when it is an address in an allowed domain: the address in lowercase.
    pub(crate) fn allowed_address(&self, login: &str) -> Option<String> {
        let login = login.trim().to_lowercase();
        let (local, domain) = login.rsplit_once('@')?;
        if local.is_empty() || local.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        self.allowed_domains
            .iter()
            .any(|d| d.trim().trim_start_matches('@').eq_ignore_ascii_case(domain))
            .then_some(login)
    }
}

impl SourceConfig {
    /// The kind.
    pub fn kind(&self) -> SourceKind {
        match self {
            Self::Oidc(_) => SourceKind::Oidc,
            Self::Ldap(_) => SourceKind::Ldap,
            Self::Smtp(_) => SourceKind::Smtp,
        }
    }

    /// Reads the settings of `kind` from a JSON object (the members of the kind's struct: what the
    /// interfaces collect). A missing or wrongly typed member is `Invalid` on that member.
    pub fn from_settings(kind: SourceKind, settings: serde_json::Map<String, Value>) -> Result<Self, Error> {
        let mut object = settings;
        object.insert("kind".to_owned(), Value::String(kind.as_str().to_owned()));
        serde_json::from_value(Value::Object(object)).map_err(|error| {
            let text = error.to_string();
            let field = if text.starts_with("unknown variant") {
                "provider".to_owned()
            } else {
                text.split('`')
                    .nth(1)
                    .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
                    .unwrap_or("settings")
                    .to_owned()
            };
            let code = if text.starts_with("missing field") {
                codes::REQUIRED
            } else {
                codes::INVALID
            };
            Error::invalid(field, code)
        })
    }

    /// Checks the settings; all faults at once.
    pub(crate) fn validate(&self) -> Result<(), Error> {
        let mut fields = Vec::new();
        match self {
            Self::Oidc(config) => config.validate(&mut fields),
            Self::Ldap(config) => config.validate(&mut fields),
            Self::Smtp(config) => config.validate(&mut fields),
        }
        if fields.is_empty() {
            Ok(())
        } else {
            Err(Error::Invalid { fields })
        }
    }

    /// The policy of automatic registration and group mapping the kind carries, if it has one.
    pub fn sign_in_policy(&self) -> Option<&SignInPolicy> {
        match self {
            Self::Oidc(config) => Some(&config.policy),
            Self::Ldap(config) => Some(&config.policy),
            Self::Smtp(config) => Some(&config.policy),
        }
    }
}

/// The rules every source applies to the people who come through it. Kinds embed it with
/// `#[serde(flatten)]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignInPolicy {
    /// Create an account for a person who signs in for the first time, as far as the instance's
    /// registration policy (E04.6) allows it: `closed` forbids it, `approval` creates a disabled account
    /// that waits, `open` an active one; the allow-list of e-mail domains applies.
    #[serde(default = "yes")]
    pub auto_register: bool,
    /// Refuse an address the provider did not mark as verified (default on).
    #[serde(default = "yes")]
    pub require_verified_email: bool,
    /// Teams to put people in by their groups at the source (members of a mapped team whose group the
    /// source no longer reports are taken out).
    #[serde(default)]
    pub group_mappings: Vec<GroupMapping>,
    /// People in this group are site administrators; others lose the flag when they sign in (never the last
    /// administrator). Empty: the flag is left alone.
    #[serde(default)]
    pub admin_group: Option<String>,
    /// Only people in this group may sign in. Empty: everyone the source authenticates.
    #[serde(default)]
    pub required_group: Option<String>,
    /// Copy the picture the source reports into the account's avatar at each sign-in.
    #[serde(default)]
    pub sync_avatar: bool,
}

impl SignInPolicy {
    pub(crate) fn validate(&self, fields: &mut Vec<FieldError>) {
        if self.group_mappings.len() > GROUP_MAPPINGS_MAX {
            fields.push(FieldError::new("group_mappings", codes::TOO_LONG));
        } else if self.group_mappings.iter().any(|m| {
            m.group.trim().is_empty() || m.organization.trim().is_empty() || m.team.trim().is_empty()
        }) {
            fields.push(FieldError::new("group_mappings", codes::INVALID));
        }
    }
}

fn yes() -> bool {
    true
}

impl Default for SignInPolicy {
    fn default() -> Self {
        Self {
            auto_register: true,
            require_verified_email: true,
            group_mappings: Vec::new(),
            admin_group: None,
            required_group: None,
            sync_avatar: false,
        }
    }
}

/// A group at the source and the team of an organization it puts people in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMapping {
    /// The group, as the source reports it.
    pub group: String,
    /// The organization.
    pub organization: String,
    /// The team of the organization.
    pub team: String,
}

/// Which provider the settings are for. Presets fill in endpoints and defaults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// Any OpenID Connect provider with a discovery document at `issuer_url`.
    #[default]
    Generic,
    /// GitHub (plain OAuth2: the user API instead of an ID token).
    Github,
    /// GitLab (gitlab.com or `issuer_url`).
    Gitlab,
    /// Google.
    Google,
    /// Microsoft identity platform (`tenant`).
    Microsoft,
    /// Keycloak (`issuer_url` is the realm URL).
    Keycloak,
    /// Authentik (`issuer_url` is the application's issuer).
    Authentik,
    /// Plain OAuth2 with the three endpoints given by hand.
    Oauth2,
}

impl Provider {
    /// The stored and displayed form.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Google => "google",
            Self::Microsoft => "microsoft",
            Self::Keycloak => "keycloak",
            Self::Authentik => "authentik",
            Self::Oauth2 => "oauth2",
        }
    }

    /// Parses the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "generic" => Self::Generic,
            "github" => Self::Github,
            "gitlab" => Self::Gitlab,
            "google" => Self::Google,
            "microsoft" => Self::Microsoft,
            "keycloak" => Self::Keycloak,
            "authentik" => Self::Authentik,
            "oauth2" => Self::Oauth2,
            _ => return None,
        })
    }

    /// Whether the provider speaks OpenID Connect (discovery, ID token); GitHub and plain OAuth2 do not.
    pub fn is_openid(self) -> bool {
        !matches!(self, Self::Github | Self::Oauth2)
    }
}

/// The settings of an OpenID Connect or OAuth2 source.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct OidcConfig {
    /// The provider (default `generic`).
    #[serde(default)]
    pub provider: Provider,
    /// The issuer URL whose `/.well-known/openid-configuration` is fetched: required for `generic`,
    /// `keycloak` and `authentik`; optional for `gitlab` (default `https://gitlab.com`).
    #[serde(default)]
    pub issuer_url: Option<String>,
    /// The tenant of `microsoft` (a tenant id or domain; default `common`).
    #[serde(default)]
    pub tenant: Option<String>,
    /// The client id the provider gave this instance.
    pub client_id: String,
    /// The client secret. `None` on an update keeps the stored one; views never show it.
    #[serde(default)]
    pub client_secret: Option<String>,
    /// More scopes than the preset asks for (`openid profile email`, `read:user user:email` for GitHub).
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Overrides the authorization endpoint (required for `oauth2`).
    #[serde(default)]
    pub authorization_endpoint: Option<String>,
    /// Overrides the token endpoint (required for `oauth2`).
    #[serde(default)]
    pub token_endpoint: Option<String>,
    /// Overrides the userinfo endpoint (required for `oauth2`; for `github` the user API).
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    /// The claim with the stable subject for plain OAuth2 (`id` for GitHub, else `sub`).
    #[serde(default)]
    pub claim_subject: Option<String>,
    /// The claim for the user name (default `preferred_username`, `login` for GitHub).
    #[serde(default)]
    pub claim_username: Option<String>,
    /// The claim for the e-mail address (default `email`).
    #[serde(default)]
    pub claim_email: Option<String>,
    /// The claim for the full name (default `name`).
    #[serde(default)]
    pub claim_name: Option<String>,
    /// The claim for the picture URL (default `picture`, `avatar_url` for GitHub).
    #[serde(default)]
    pub claim_picture: Option<String>,
    /// The claim for the groups, a list of strings (default `groups`, `groups_direct` for GitLab).
    #[serde(default)]
    pub claim_groups: Option<String>,
    /// Registration, group mapping and the like.
    #[serde(flatten)]
    pub policy: SignInPolicy,
}

impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("provider", &self.provider)
            .field("issuer_url", &self.issuer_url)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

impl OidcConfig {
    /// Minimal settings for `provider` with a client.
    pub fn new(provider: Provider, client_id: impl Into<String>, client_secret: Option<String>) -> Self {
        Self {
            provider,
            issuer_url: None,
            tenant: None,
            client_id: client_id.into(),
            client_secret,
            scopes: Vec::new(),
            authorization_endpoint: None,
            token_endpoint: None,
            userinfo_endpoint: None,
            claim_subject: None,
            claim_username: None,
            claim_email: None,
            claim_name: None,
            claim_picture: None,
            claim_groups: None,
            policy: SignInPolicy::default(),
        }
    }

    fn validate(&self, fields: &mut Vec<FieldError>) {
        let mut bad = |field: &'static str, code: &'static str| fields.push(FieldError::new(field, code));
        if self.client_id.trim().is_empty() {
            bad("client_id", codes::REQUIRED);
        } else if self.client_id.len() > 512 {
            bad("client_id", codes::TOO_LONG);
        }
        let url_ok = |value: &Option<String>| value.as_deref().is_none_or(|v| http_url(v).is_some());
        if !url_ok(&self.issuer_url) {
            bad("issuer_url", codes::INVALID);
        }
        if !url_ok(&self.authorization_endpoint) {
            bad("authorization_endpoint", codes::INVALID);
        }
        if !url_ok(&self.token_endpoint) {
            bad("token_endpoint", codes::INVALID);
        }
        if !url_ok(&self.userinfo_endpoint) {
            bad("userinfo_endpoint", codes::INVALID);
        }
        let given = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
        match self.provider {
            Provider::Generic | Provider::Keycloak | Provider::Authentik if !given(&self.issuer_url) => {
                bad("issuer_url", codes::REQUIRED);
            }
            Provider::Oauth2 => {
                if !given(&self.authorization_endpoint) {
                    bad("authorization_endpoint", codes::REQUIRED);
                }
                if !given(&self.token_endpoint) {
                    bad("token_endpoint", codes::REQUIRED);
                }
                if !given(&self.userinfo_endpoint) {
                    bad("userinfo_endpoint", codes::REQUIRED);
                }
            }
            _ => {}
        }
        if self.scopes.len() > 50
            || self
                .scopes
                .iter()
                .any(|s| s.is_empty() || s.len() > 200 || s.contains(' '))
        {
            bad("scopes", codes::INVALID);
        }
        for claim in [
            &self.claim_subject,
            &self.claim_username,
            &self.claim_email,
            &self.claim_name,
            &self.claim_picture,
            &self.claim_groups,
        ] {
            if claim.as_deref().is_some_and(|c| c.len() > 100) {
                bad("claims", codes::TOO_LONG);
            }
        }
        self.policy.validate(fields);
    }
}

/// `value` as an `http` or `https` URL with a host, or `None`.
pub(crate) fn http_url(value: &str) -> Option<Url> {
    let url = Url::parse(value.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.host_str().is_some()).then_some(url)
}

/// The names of the members of a stored JSON config that are secrets, from the config's `kind`.
pub(crate) fn secret_members(value: &Value) -> &'static [&'static str] {
    value
        .get("kind")
        .and_then(Value::as_str)
        .and_then(SourceKind::parse)
        .map(SourceKind::secret_fields)
        .unwrap_or(&[])
}

/// The preset's endpoints and defaults, resolved from the settings.
#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    pub openid: bool,
    pub issuer: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub userinfo_endpoint: Option<String>,
    pub emails_endpoint: Option<String>,
    pub scopes: Vec<String>,
    pub claim_subject: String,
    pub claim_username: String,
    pub claim_email: String,
    pub claim_name: String,
    pub claim_picture: String,
    pub claim_groups: String,
    /// Microsoft's multi-tenant issuer contains `{tenantid}`.
    pub issuer_is_template: bool,
}

impl OidcConfig {
    /// Resolves presets and defaults.
    pub(crate) fn resolve(&self) -> Resolved {
        let trim = |v: &Option<String>| v.as_deref().map(|s| s.trim().trim_end_matches('/').to_owned());
        let mut scopes: Vec<String> = match self.provider {
            Provider::Github => vec!["read:user".into(), "user:email".into()],
            Provider::Oauth2 => Vec::new(),
            _ => vec!["openid".into(), "profile".into(), "email".into()],
        };
        for scope in &self.scopes {
            if !scopes.contains(scope) {
                scopes.push(scope.clone());
            }
        }
        let issuer = match self.provider {
            Provider::Google => Some("https://accounts.google.com".to_owned()),
            Provider::Gitlab => Some(trim(&self.issuer_url).unwrap_or_else(|| "https://gitlab.com".into())),
            Provider::Microsoft => {
                let tenant = self
                    .tenant
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .unwrap_or("common");
                Some(format!("https://login.microsoftonline.com/{tenant}/v2.0"))
            }
            Provider::Generic | Provider::Keycloak | Provider::Authentik => trim(&self.issuer_url),
            Provider::Github | Provider::Oauth2 => None,
        };
        let github = self.provider == Provider::Github;
        let userinfo =
            trim(&self.userinfo_endpoint).or_else(|| github.then(|| "https://api.github.com/user".into()));
        Resolved {
            openid: self.provider.is_openid(),
            issuer_is_template: self.provider == Provider::Microsoft
                && matches!(
                    self.tenant.as_deref().map(str::trim),
                    None | Some("" | "common" | "organizations" | "consumers")
                ),
            issuer,
            authorization_endpoint: trim(&self.authorization_endpoint)
                .or_else(|| github.then(|| "https://github.com/login/oauth/authorize".into())),
            token_endpoint: trim(&self.token_endpoint)
                .or_else(|| github.then(|| "https://github.com/login/oauth/access_token".into())),
            emails_endpoint: github.then(|| format!("{}/emails", userinfo.clone().unwrap_or_default())),
            userinfo_endpoint: userinfo,
            scopes,
            claim_subject: self
                .claim_subject
                .clone()
                .unwrap_or_else(|| if github { "id" } else { "sub" }.into()),
            claim_username: self
                .claim_username
                .clone()
                .unwrap_or_else(|| if github { "login" } else { "preferred_username" }.into()),
            claim_email: self.claim_email.clone().unwrap_or_else(|| "email".into()),
            claim_name: self.claim_name.clone().unwrap_or_else(|| "name".into()),
            claim_picture: self
                .claim_picture
                .clone()
                .unwrap_or_else(|| if github { "avatar_url" } else { "picture" }.into()),
            claim_groups: self.claim_groups.clone().unwrap_or_else(|| {
                if self.provider == Provider::Gitlab {
                    "groups_direct"
                } else {
                    "groups"
                }
                .into()
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_resolve_their_endpoints() {
        let github = OidcConfig::new(Provider::Github, "id", None).resolve();
        assert!(!github.openid);
        assert_eq!(
            github.userinfo_endpoint.as_deref(),
            Some("https://api.github.com/user")
        );
        assert_eq!(
            github.emails_endpoint.as_deref(),
            Some("https://api.github.com/user/emails")
        );
        let ms = OidcConfig::new(Provider::Microsoft, "id", None).resolve();
        assert_eq!(
            ms.issuer.as_deref(),
            Some("https://login.microsoftonline.com/common/v2.0")
        );
        assert!(ms.issuer_is_template);
        let mut gitlab = OidcConfig::new(Provider::Gitlab, "id", None);
        assert_eq!(gitlab.resolve().issuer.as_deref(), Some("https://gitlab.com"));
        gitlab.issuer_url = Some("https://git.example.com/".into());
        assert_eq!(
            gitlab.resolve().issuer.as_deref(),
            Some("https://git.example.com")
        );
    }

    #[test]
    fn settings_are_validated() {
        let mut generic = OidcConfig::new(Provider::Generic, "id", None);
        let err = SourceConfig::Oidc(generic.clone()).validate().unwrap_err();
        assert!(matches!(err, Error::Invalid { ref fields } if fields[0].field == "issuer_url"));
        generic.issuer_url = Some("https://idp.example.com".into());
        SourceConfig::Oidc(generic.clone()).validate().unwrap();
        generic.issuer_url = Some("ftp://x".into());
        assert!(SourceConfig::Oidc(generic).validate().is_err());
        assert!(
            SourceConfig::Ldap(LdapConfig::new("", "dc=x"))
                .validate()
                .is_err()
        );
    }
}
