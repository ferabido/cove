//! Authentication sources (E04.15, E04.12): the `admin` toolset adds, changes, orders, tests and deletes the
//! ways of signing in through other services and switches local passwords off; the `users` toolset lists
//! and unlinks the external accounts of a user. The rules are in `cove_core::auth_sources`.
//!
//! Secrets never appear in a result: a source's settings show `client_secret_set` or `bind_password_set` instead.

use cove_core::auth_sources::{
    self, AuthSource, CreateAuthSource, SourceConfig, SourceKind, UpdateAuthSource,
};
use cove_core::instance::{self, UpdateInstanceSettings};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::check_confirm;

const READ_ADMIN: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Admin)];
const WRITE_ADMIN: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];
const READ_USER: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::User),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const WRITE_USER: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::User),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];

/// `list_auth_sources`.
pub const LIST_AUTH_SOURCES: ToolSpec = ToolSpec {
    name: "list_auth_sources",
    title: "List authentication sources",
    description: "List the ways people sign in through other services: OpenID Connect and OAuth2 providers, LDAP and Active Directory directories, SMTP servers, in the order of the sign-in page and of the password tries. Shows settings without secrets (client_secret_set, bind_password_set), the redirect URL of an OpenID source, linked accounts, the last connection test and the last LDAP synchronisation. Administrators only.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_ADMIN,
    budget: Budget::DEFAULT,
};

/// `create_auth_source`.
pub const CREATE_AUTH_SOURCE: ToolSpec = ToolSpec {
    name: "create_auth_source",
    title: "Add an authentication source",
    description: "Add an authentication source; give exactly one of oidc (a provider with a button on the sign-in page), ldap (a directory checked with the password form: host, security, bind_dn and bind_password, user_base, user_filter with %s for the login, or mode simple with user_dn_template) or smtp (a mail server whose AUTH checks the password; host, allowed_domains). Then run test_auth_source. First sign-ins create accounts only as far as the registration policy allows. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: false },
    open_world: false,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// `update_auth_source`.
pub const UPDATE_AUTH_SOURCE: ToolSpec = ToolSpec {
    name: "update_auth_source",
    title: "Change an authentication source",
    description: "Change an authentication source: its name, enabled flag (disabling hides the button and stops sign-ins; linked accounts stay) and any of the settings of its kind (give the oidc, ldap or smtp object that matches the source). Only what you give changes; a client_secret or bind_password you leave out stays. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// `delete_auth_source`.
pub const DELETE_AUTH_SOURCE: ToolSpec = ToolSpec {
    name: "delete_auth_source",
    title: "Delete an authentication source",
    description: "Delete an authentication source and the links of its accounts (the accounts stay). Refused while accounts without a password or passkey could sign in only through it. Cannot be undone. Give confirm with the source's name. Administrators only.",
    toolset: "admin",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// `reorder_auth_sources`.
pub const REORDER_AUTH_SOURCES: ToolSpec = ToolSpec {
    name: "reorder_auth_sources",
    title: "Order the authentication sources",
    description: "Put the authentication sources in the given order (their ids, first first); sources not named follow in their old order. The order is that of the buttons on the sign-in page. Returns the sources. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// `test_auth_source`.
pub const TEST_AUTH_SOURCE: ToolSpec = ToolSpec {
    name: "test_auth_source",
    title: "Test an authentication source",
    description: "Test the connection of an authentication source: OpenID Connect discovery and signing keys, plain OAuth2 endpoints, for LDAP the connection, the service account bind and the user search, for SMTP the connection and its security (no login is tried). The outcome is stored with the source. A source that does not work is a result with ok false, not an error. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: true,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// `sync_auth_source`.
pub const SYNC_AUTH_SOURCE: ToolSpec = ToolSpec {
    name: "sync_auth_source",
    title: "Synchronise an LDAP source now",
    description: "Run the synchronisation of an LDAP source now (it also runs by itself at the source's interval when sync_enabled): linked accounts take over name, address, mapped groups, the administrator flag and the SSH keys that came from the directory; accounts the directory no longer has are disabled when sync_disable_missing is on, and enabled again when the person returns. Nothing is disabled when the directory returns nobody. Administrators only.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: true,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// `set_local_password_policy`.
pub const SET_LOCAL_PASSWORD_POLICY: ToolSpec = ToolSpec {
    name: "set_local_password_policy",
    title: "Switch local passwords off or on",
    description: "With disabled true only site administrators may sign in with a password (also for git over HTTP); everybody else uses an authentication source or a passkey. Needs at least one enabled source (conflict last_sign_in_method). Administrators keep their passwords as a fallback. Returns the policy now in force.",
    toolset: "admin",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_ADMIN,
    budget: Budget::DEFAULT,
};

/// `list_linked_accounts`.
pub const LIST_LINKED_ACCOUNTS: ToolSpec = ToolSpec {
    name: "list_linked_accounts",
    title: "List linked accounts",
    description: "List the external accounts (GitHub, Google, a company login, ...) linked to your account, or to another user's (administrators). Each has an id for unlink_linked_account, the source's name and what the source reported.",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_USER,
    budget: Budget::DEFAULT,
};

/// `unlink_linked_account`.
pub const UNLINK_LINKED_ACCOUNT: ToolSpec = ToolSpec {
    name: "unlink_linked_account",
    title: "Unlink an external account",
    description: "Remove the link between your account and an external account (id from list_linked_accounts). Refused with conflict last_sign_in_method when it is your last way to sign in: set a password or add a passkey first. Give confirm with the id as text. Linking is done on the web interface.",
    toolset: "users",
    effect: Effect::Destructive { idempotent: false },
    open_world: false,
    scopes: WRITE_USER,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_AUTH_SOURCES, list_auth_sources)
        .add(CREATE_AUTH_SOURCE, create_auth_source)
        .add(UPDATE_AUTH_SOURCE, update_auth_source)
        .add(DELETE_AUTH_SOURCE, delete_auth_source)
        .add(REORDER_AUTH_SOURCES, reorder_auth_sources)
        .add(TEST_AUTH_SOURCE, test_auth_source)
        .add(SYNC_AUTH_SOURCE, sync_auth_source)
        .add(SET_LOCAL_PASSWORD_POLICY, set_local_password_policy)
        .add(LIST_LINKED_ACCOUNTS, list_linked_accounts)
        .add(UNLINK_LINKED_ACCOUNT, unlink_linked_account);
}

// ---- Input ---------------------------------------------------------------------------------------------

/// A group at the provider and the team it puts people in.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupMappingInput {
    /// The group, as the provider reports it.
    pub group: String,
    /// The organization's name.
    pub organization: String,
    /// The team's name in that organization.
    pub team: String,
}

/// The settings of an OpenID Connect or OAuth2 provider.
#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OidcSettings {
    /// `generic` (default), `github`, `gitlab`, `google`, `microsoft`, `keycloak`, `authentik` or `oauth2`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The issuer URL whose discovery document is fetched: required for generic, keycloak (the realm URL)
    /// and authentik; optional for gitlab (default `https://gitlab.com`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_url: Option<String>,
    /// The tenant of microsoft (default common).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<String>,
    /// The client id the provider gave this instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The client secret. Stored sealed, never shown again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// More scopes than the preset asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    /// The authorization endpoint (required for oauth2; overrides the preset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_endpoint: Option<String>,
    /// The token endpoint (required for oauth2; overrides the preset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    /// The userinfo endpoint (required for oauth2; overrides the preset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userinfo_endpoint: Option<String>,
    /// The claim with the stable subject (plain OAuth2 only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_subject: Option<String>,
    /// The claim for the user name (default preferred_username).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_username: Option<String>,
    /// The claim for the e-mail address (default email).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_email: Option<String>,
    /// The claim for the full name (default name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_name: Option<String>,
    /// The claim for the picture URL (default picture).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_picture: Option<String>,
    /// The claim with the list of groups (default groups).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_groups: Option<String>,
    /// Create an account at a first sign-in (default true), as far as the registration policy allows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_register: Option<bool>,
    /// Refuse addresses the provider does not call verified (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_verified_email: Option<bool>,
    /// Group to team mappings; the list replaces the stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_mappings: Option<Vec<GroupMappingInput>>,
    /// Members of this group are site administrators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_group: Option<String>,
    /// Only members of this group may sign in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_group: Option<String>,
    /// Copy the provider's picture into the avatar at each sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_avatar: Option<bool>,
}

impl OidcSettings {
    fn into_map(self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// The settings of an LDAP or Active Directory source.
#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LdapSettings {
    /// Host name of the directory (the name its certificate has).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Port; 0 or absent takes 389 (636 for ldaps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// `starttls` (default), `ldaps` or `none` (clear text: only on a trusted link).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
    /// Accept a certificate that does not verify. Discouraged: prefer ca_certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_verify: Option<bool>,
    /// A certificate authority (PEM) to trust besides the system's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_certificate: Option<String>,
    /// `bind_dn` (default: search with the service account, then bind as the person) or `simple` (bind with user_dn_template).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// The service account's DN; empty: anonymous searches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_dn: Option<String>,
    /// The service account's password. Stored sealed, never shown again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_password: Option<String>,
    /// Where people are searched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_base: Option<String>,
    /// Finds one person; %s is the login (escaped). Default (&(objectClass=inetOrgPerson)(uid=%s)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_filter: Option<String>,
    /// simple mode: the DN to bind with, %s is the login, for example uid=%s,ou=people,dc=example,dc=org.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_dn_template: Option<String>,
    /// People matching it are site administrators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_filter: Option<String>,
    /// People matching it are refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restricted_filter: Option<String>,
    /// The user name attribute (default uid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_username: Option<String>,
    /// The full name attribute (default cn).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_full_name: Option<String>,
    /// The e-mail attribute (default mail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_email: Option<String>,
    /// The attribute with SSH public keys, one per value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_ssh_keys: Option<String>,
    /// The attribute with the picture (jpegPhoto); used with sync_avatar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_avatar: Option<String>,
    /// The attribute that identifies an entry for good (default entryUUID; objectGUID on Active Directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_unique_id: Option<String>,
    /// Where groups are searched; empty: no group synchronisation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_base: Option<String>,
    /// Selects the groups (default (objectClass=*)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_filter: Option<String>,
    /// The group attribute listing members (default member).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_member_attribute: Option<String>,
    /// The person's attribute that members are listed by (default dn; uid for memberUid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_user_attribute: Option<String>,
    /// Seconds for connecting and each operation (default 10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Synchronise the accounts periodically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_enabled: Option<bool>,
    /// Seconds between synchronisations (default 3600, at least 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_interval_secs: Option<u64>,
    /// Disable accounts the directory no longer has (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_disable_missing: Option<bool>,
    /// Create an account at a first sign-in (default true), as far as the registration policy allows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_register: Option<bool>,
    /// Group to team mappings (group = the group's cn or DN); the list replaces the stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_mappings: Option<Vec<GroupMappingInput>>,
    /// Members of this group (cn or DN) are site administrators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin_group: Option<String>,
    /// Only members of this group may sign in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_group: Option<String>,
    /// Copy the directory's picture into the avatar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_avatar: Option<bool>,
}

impl LdapSettings {
    fn into_map(self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// The settings of an SMTP source: the server's `AUTH` checks the password of a login that is an e-mail address.
#[derive(Debug, Default, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SmtpSettings {
    /// Host name of the SMTP server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Port; 0 or absent takes 587 (465 for tls, 25 for none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// `start_tls` (default), `tls` or `none` (clear text: only on a trusted link).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security: Option<String>,
    /// Accept a certificate that does not verify. Discouraged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_verify: Option<bool>,
    /// The login must be an address in one of these domains; the list replaces the stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_domains: Option<Vec<String>>,
    /// Create an account at a first sign-in (default true), as far as the registration policy allows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_register: Option<bool>,
}

impl SmtpSettings {
    fn into_map(self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// Input of `create_auth_source`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAuthSourceInput {
    /// The name on the sign-in button, unique without regard to case.
    pub name: String,
    /// Enabled at once (default true).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The settings of an OpenID Connect or OAuth2 provider.
    #[serde(default)]
    pub oidc: Option<OidcSettings>,
    /// The settings of an LDAP or Active Directory source.
    #[serde(default)]
    pub ldap: Option<LdapSettings>,
    /// The settings of an SMTP source.
    #[serde(default)]
    pub smtp: Option<SmtpSettings>,
}

/// Input of `update_auth_source`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAuthSourceInput {
    /// The source's id, from list_auth_sources.
    pub id: i64,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// Enable or disable.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// The oidc settings to change.
    #[serde(default)]
    pub oidc: Option<OidcSettings>,
    /// The ldap settings to change.
    #[serde(default)]
    pub ldap: Option<LdapSettings>,
    /// The smtp settings to change.
    #[serde(default)]
    pub smtp: Option<SmtpSettings>,
}

/// Input of `delete_auth_source`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteAuthSourceInput {
    /// The source's id.
    pub id: i64,
    /// The source's name, to confirm which one is deleted. A wrong name changes nothing.
    pub confirm: String,
}

/// Input of `sync_auth_source`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncAuthSourceInput {
    /// The LDAP source's id.
    pub id: i64,
}

/// Input of `reorder_auth_sources`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReorderAuthSourcesInput {
    /// The source ids in the wanted order.
    pub ids: Vec<i64>,
}

/// Input of `test_auth_source`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestAuthSourceInput {
    /// The source's id.
    pub id: i64,
}

/// Input of `set_local_password_policy`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetLocalPasswordPolicyInput {
    /// `true`: only site administrators may use passwords; `false`: everybody may.
    pub disabled: bool,
}

/// Input of `list_linked_accounts`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListLinkedAccountsInput {
    /// Whose accounts: a user name or id (administrators); default yourself.
    #[serde(default)]
    pub user: Option<crate::tools::users::UserArg>,
}

/// Input of `unlink_linked_account`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnlinkLinkedAccountInput {
    /// The id from list_linked_accounts.
    pub id: i64,
    /// The id as text, to confirm which link goes. A wrong value changes nothing.
    pub confirm: String,
}

// ---- Output --------------------------------------------------------------------------------------------

/// An authentication source.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AuthSourceView {
    /// The id.
    pub id: i64,
    /// The kind: oidc, ldap or smtp.
    pub kind: String,
    /// The name.
    pub name: Untrusted,
    /// Whether people can sign in with it.
    pub enabled: bool,
    /// The place in the order, 1 first.
    pub position: i64,
    /// The settings without secrets; `<secret>_set` says whether a secret is stored.
    pub settings: Value,
    /// The redirect URL to register at the provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    /// How many accounts are linked to it.
    pub linked_accounts: i64,
    /// The last connection test.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_test: Option<TestView>,
    /// The last synchronisation (LDAP sources with sync_enabled).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sync: Option<TestView>,
}

/// A connection test.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TestView {
    /// Whether the source works.
    pub ok: bool,
    /// What the test found.
    pub message: String,
    /// When it ran (RFC 3339, UTC); absent for a result just returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

impl From<AuthSource> for AuthSourceView {
    fn from(source: AuthSource) -> Self {
        let mut settings = source.config;
        if let Value::Object(map) = &mut settings {
            map.remove("kind");
        }
        Self {
            id: source.id,
            kind: source.kind.as_str().to_owned(),
            name: Untrusted::new(source.name),
            enabled: source.enabled,
            position: source.position,
            settings,
            callback_url: source.callback_url,
            linked_accounts: source.linked_accounts,
            last_test: source.last_test.map(|t| TestView {
                ok: t.ok,
                message: t.message,
                at: Some(t.at.to_string()),
            }),
            last_sync: source.last_sync.map(|t| TestView {
                ok: t.ok,
                message: t.message,
                at: Some(t.at.to_string()),
            }),
        }
    }
}

impl ToolOutput for AuthSourceView {}

/// The sources.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AuthSourceList {
    /// The sources in the order of the sign-in page.
    pub sources: Vec<AuthSourceView>,
}

impl ToolOutput for AuthSourceList {}

impl ToolOutput for TestView {}

/// The local password policy.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LocalPasswordPolicy {
    /// Whether local passwords are off (site administrators keep theirs).
    pub disabled: bool,
}

impl ToolOutput for LocalPasswordPolicy {}

/// An external account linked to a user.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LinkedAccountView {
    /// The id, for unlink_linked_account.
    pub id: i64,
    /// The source's name.
    pub source: Untrusted,
    /// The source's kind.
    pub kind: String,
    /// The login name the source reported.
    pub login: Untrusted,
    /// The e-mail address the source reported.
    pub email: Untrusted,
    /// When it was linked (RFC 3339, UTC).
    pub linked_at: String,
    /// The last sign-in through it, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sign_in_at: Option<String>,
}

/// The linked accounts.
#[derive(Debug, Serialize, JsonSchema)]
pub struct LinkedAccountList {
    /// The accounts, oldest first.
    pub accounts: Vec<LinkedAccountView>,
}

impl ToolOutput for LinkedAccountList {}

/// The result of a change.
#[derive(Debug, Serialize, JsonSchema)]
pub struct AuthChanged {
    /// What happened.
    pub message: String,
}

impl ToolOutput for AuthChanged {}

// ---- Handlers ------------------------------------------------------------------------------------------

async fn list_auth_sources(
    call: ToolCall,
    _input: crate::tools::mail::NoInput,
) -> Result<AuthSourceList, ToolError> {
    let sources = auth_sources::list_auth_sources(call.ctx(), call.actor()).await?;
    Ok(AuthSourceList {
        sources: sources.into_iter().map(Into::into).collect(),
    })
}

/// The kind the input named and its settings.
type KindSettings = (SourceKind, Map<String, Value>);

/// The kind and settings of the one settings object given; two of them are an error.
fn one_kind(
    oidc: Option<OidcSettings>,
    ldap: Option<LdapSettings>,
    smtp: Option<SmtpSettings>,
) -> Result<Option<KindSettings>, ToolError> {
    match (oidc, ldap, smtp) {
        (None, None, None) => Ok(None),
        (Some(o), None, None) => Ok(Some((SourceKind::Oidc, o.into_map()))),
        (None, Some(l), None) => Ok(Some((SourceKind::Ldap, l.into_map()))),
        (None, None, Some(m)) => Ok(Some((SourceKind::Smtp, m.into_map()))),
        _ => Err(ToolError::from(cove_core::Error::invalid(
            "settings",
            cove_core::codes::INVALID,
        ))),
    }
}

async fn create_auth_source(
    call: ToolCall,
    input: CreateAuthSourceInput,
) -> Result<AuthSourceView, ToolError> {
    let (kind, settings) = one_kind(input.oidc, input.ldap, input.smtp)?.ok_or_else(|| {
        // Exactly one of oidc, ldap, smtp.
        ToolError::from(cove_core::Error::invalid("settings", cove_core::codes::REQUIRED))
    })?;
    let config = SourceConfig::from_settings(kind, settings).map_err(ToolError::from)?;
    let created = auth_sources::create_auth_source(
        call.ctx(),
        call.actor(),
        CreateAuthSource {
            name: input.name,
            config,
            enabled: input.enabled.unwrap_or(true),
        },
    )
    .await?;
    Ok(created.into())
}

async fn update_auth_source(
    call: ToolCall,
    input: UpdateAuthSourceInput,
) -> Result<AuthSourceView, ToolError> {
    let settings = one_kind(input.oidc, input.ldap, input.smtp)?
        .map(|(_, settings)| settings)
        .filter(|m| !m.is_empty());
    let updated = auth_sources::update_auth_source(
        call.ctx(),
        call.actor(),
        UpdateAuthSource {
            id: input.id,
            name: input.name,
            enabled: input.enabled,
            settings,
        },
    )
    .await?;
    Ok(updated.into())
}

async fn delete_auth_source(call: ToolCall, input: DeleteAuthSourceInput) -> Result<AuthChanged, ToolError> {
    let source = auth_sources::get_auth_source(call.ctx(), call.actor(), input.id).await?;
    check_confirm(&input.confirm, &source.name)?;
    auth_sources::delete_auth_source(call.ctx(), call.actor(), input.id).await?;
    Ok(AuthChanged {
        message: "The authentication source is deleted; its links are gone, the accounts stay.".to_owned(),
    })
}

async fn reorder_auth_sources(
    call: ToolCall,
    input: ReorderAuthSourcesInput,
) -> Result<AuthSourceList, ToolError> {
    let sources = auth_sources::reorder_auth_sources(call.ctx(), call.actor(), input.ids).await?;
    Ok(AuthSourceList {
        sources: sources.into_iter().map(Into::into).collect(),
    })
}

async fn test_auth_source(call: ToolCall, input: TestAuthSourceInput) -> Result<TestView, ToolError> {
    let outcome = auth_sources::test_auth_source(call.ctx(), call.actor(), input.id).await?;
    Ok(TestView {
        ok: outcome.ok,
        message: outcome.message,
        at: None,
    })
}

async fn sync_auth_source(call: ToolCall, input: SyncAuthSourceInput) -> Result<TestView, ToolError> {
    let outcome = auth_sources::sync_auth_source(call.ctx(), call.actor(), input.id).await?;
    Ok(TestView {
        ok: outcome.ok,
        message: outcome.message,
        at: None,
    })
}

async fn set_local_password_policy(
    call: ToolCall,
    input: SetLocalPasswordPolicyInput,
) -> Result<LocalPasswordPolicy, ToolError> {
    let settings = instance::update_instance_settings(
        call.ctx(),
        call.actor(),
        UpdateInstanceSettings {
            local_passwords_disabled: Some(input.disabled),
            ..Default::default()
        },
    )
    .await?;
    Ok(LocalPasswordPolicy {
        disabled: settings.local_passwords_disabled,
    })
}

async fn list_linked_accounts(
    call: ToolCall,
    input: ListLinkedAccountsInput,
) -> Result<LinkedAccountList, ToolError> {
    let identities = match input.user {
        Some(user) => auth_sources::list_identities(call.ctx(), call.actor(), user.into()).await?,
        None => auth_sources::list_my_identities(call.ctx(), call.actor()).await?,
    };
    Ok(LinkedAccountList {
        accounts: identities
            .into_iter()
            .map(|i| LinkedAccountView {
                id: i.id,
                source: Untrusted::new(i.source_name),
                kind: i.kind.as_str().to_owned(),
                login: Untrusted::new(i.login_name),
                email: Untrusted::new(i.email),
                linked_at: i.created_at.to_string(),
                last_sign_in_at: i.last_sign_in_at.map(|t| t.to_string()),
            })
            .collect(),
    })
}

async fn unlink_linked_account(
    call: ToolCall,
    input: UnlinkLinkedAccountInput,
) -> Result<AuthChanged, ToolError> {
    check_confirm(&input.confirm, &input.id.to_string())?;
    auth_sources::unlink_identity(call.ctx(), call.actor(), input.id).await?;
    Ok(AuthChanged {
        message: "The external account is unlinked.".to_owned(),
    })
}
