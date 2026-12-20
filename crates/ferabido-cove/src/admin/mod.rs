//! `ferabido-cove admin ...` (E14.1): users and access tokens from the command line, on a stopped or a running
//! instance.
//!
//! - **Stopped instance.** The command opens the data directory (taking the instance lock) and the store,
//!   builds the service context like the server does (`app::build_ctx`), runs the operation and
//!   exits.
//! - **Running instance.** When the data directory is locked by a running server, the command sends the
//!   operation over the server's control socket ([`crate::control`]) instead; the server runs it.
//! - **Who acts.** Both ways the operation runs as `Actor::System`: the operating system user who can open
//!   the data directory or the socket owns the instance anyway (docs/concept/08-security.md, "Local
//!   administration").
//! - **An interface only.** Arguments become an [`ops::AdminOp`]; results and error codes become English
//!   text, or JSON with `--json`. The services decide everything else.
//! - **Secrets.** Passwords are never command line arguments (they would land in the shell history and in
//!   `ps`): `--password-file`, `--password-stdin`, or a generated one printed once. Token values are
//!   printed once.

pub mod ops;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Subcommand};
use cove_core::users::{
    DISPLAY_NAME_MAX_LEN, EMAIL_MAX_LEN, NAME_MAX_LEN, PASSWORD_MAX_LEN, PASSWORD_MIN_LEN,
};
use cove_core::{Ctx, Scopes, Timestamp, TokenId};
use cove_store::Store;
use serde_json::{Value, json};

use self::ops::{AdminOp, AdminOutput, ErrorBody, Secret, TokenView, UserInfo};
use crate::app;
use crate::config::{Loaded, LogSettings, Settings, Source};
use crate::control::{self, ControlClient};
use crate::datadir::{DataDir, DataDirError};
use crate::logging;

/// `ferabido-cove admin`: the arguments.
#[derive(Debug, Args)]
pub struct AdminArgs {
    /// Print JSON instead of text, for scripts.
    #[arg(long, global = true)]
    pub json: bool,
    /// What to administer.
    #[command(subcommand)]
    pub command: AdminCommand,
}

/// The areas of `ferabido-cove admin`.
#[derive(Debug, Subcommand)]
pub enum AdminCommand {
    /// Manage user accounts.
    User {
        /// What to do.
        #[command(subcommand)]
        command: UserCommand,
    },
    /// Manage access tokens.
    Token {
        /// What to do.
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Outgoing e-mail.
    Mail {
        /// What to do.
        #[command(subcommand)]
        command: MailCommand,
    },
    /// Authentication sources: OpenID Connect and OAuth2 providers, LDAP directories, SMTP servers.
    Auth {
        /// What to do.
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Write a consistent backup of the instance (also while it runs). Same as `ferabido-cove backup`.
    Backup {
        /// The archive to write (`.tar.gz`); it must not exist.
        file: PathBuf,
    },
    /// Compare the database with the disk, check permissions and configuration. Same as `ferabido-cove doctor`.
    Doctor {
        /// Repair what is safe to repair (orphan directories, file permissions).
        #[arg(long)]
        repair: bool,
    },
    /// Repository maintenance: garbage collection, commit-graph, sizes.
    Maintain {
        /// `gc` (default), `commit-graph` or `sizes`.
        #[arg(long, default_value = "gc")]
        task: String,
        /// Only this repository (`owner/name`); all repositories when absent.
        repository: Option<String>,
    },
    /// Verify the objects of a repository (`owner/name`).
    Check {
        /// The repository, `owner/name`.
        repository: String,
    },
    /// Repositories.
    Repo {
        /// What to do.
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Import a Gitea instance from its data directory (SQLite database, repositories, attachments; E18.9).
    GiteaImport {
        /// Gitea's data directory (holds `gitea.db`, `gitea-repositories/`, `attachments/`).
        data_dir: PathBuf,
        /// The database file when it is not `<data-dir>/gitea.db`.
        #[arg(long)]
        database: Option<PathBuf>,
        /// Read and check everything, write nothing, and print the report.
        #[arg(long)]
        dry_run: bool,
    },
}

/// `ferabido-cove admin repo ...` (E18.4)
#[derive(Debug, Subcommand)]
pub enum RepoCommand {
    /// Adopt bare repositories that already lie on this server: one repository, or a tree of
    /// `<owner>/<name>.git` directories.
    Adopt {
        /// The directory: a bare repository, or with `--tree` the root of a tree of them.
        source: PathBuf,
        /// Read the directory as a tree (`<owner>/<name>.git`, or `<name>.git` with `--owner`).
        #[arg(long)]
        tree: bool,
        /// The owner (a user or organization); for a single repository the default is no one (required).
        #[arg(long)]
        owner: Option<String>,
        /// The name of a single repository; the directory's name without `.git` by default.
        #[arg(long)]
        name: Option<String>,
        /// `move` (default; the source is gone), `copy` or `hardlink` (same file system).
        #[arg(long, default_value = "move")]
        mode: String,
        /// `public`, `internal` or `private` (default).
        #[arg(long, default_value = "private")]
        visibility: String,
    },
}

/// `ferabido-cove admin auth ...` (E04.15)
#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// List the sources in order.
    List,
    /// Show one source (its settings, the address the provider redirects back to, the last test).
    Show {
        /// The source's id (`auth list` shows it).
        id: i64,
    },
    /// Add a source.
    Add {
        /// The kind of source.
        #[command(subcommand)]
        kind: AuthAddKind,
    },
    /// Change a source: only the options given change.
    Set {
        /// The source's id.
        id: i64,
        /// A new name.
        #[arg(long, value_name = "TEXT")]
        name: Option<String>,
        /// The options of an OpenID Connect or OAuth2 source.
        #[command(flatten)]
        oidc: Box<OidcArgs>,
    },
    /// Change an LDAP source: only the options given change.
    SetLdap {
        /// The source's id.
        id: i64,
        /// A new name.
        #[arg(long, value_name = "TEXT")]
        name: Option<String>,
        /// The options.
        #[command(flatten)]
        ldap: Box<LdapArgs>,
    },
    /// Change an SMTP source: only the options given change.
    SetSmtp {
        /// The source's id.
        id: i64,
        /// A new name.
        #[arg(long, value_name = "TEXT")]
        name: Option<String>,
        /// The options.
        #[command(flatten)]
        smtp: Box<SmtpArgs>,
    },
    /// Synchronise an LDAP source now (accounts, groups, SSH keys, disabling the people the directory lost).
    Sync {
        /// The source's id.
        id: i64,
    },
    /// Let people sign in through the source.
    Enable {
        /// The source's id.
        id: i64,
    },
    /// Stop people from signing in through the source (linked accounts stay).
    Disable {
        /// The source's id.
        id: i64,
    },
    /// Put the sources in this order (the ids, first first; sources not named follow).
    Order {
        /// The ids.
        #[arg(required = true)]
        ids: Vec<i64>,
    },
    /// Test the connection of a source (OpenID: discovery document and keys; LDAP: bind and user search; SMTP: connect).
    Test {
        /// The source's id.
        id: i64,
    },
    /// Delete a source and the links of its accounts.
    Remove {
        /// The source's id.
        id: i64,
    },
    /// Switch local passwords off for everybody but site administrators, or on again.
    LocalPasswords {
        /// `off` or `on`.
        #[arg(value_parser = ["off", "on"])]
        state: String,
    },
}

/// `ferabido-cove admin auth add ...`
#[derive(Debug, Subcommand)]
pub enum AuthAddKind {
    /// An OpenID Connect or OAuth2 provider.
    Oidc {
        /// The name shown on the sign-in button.
        #[arg(long, value_name = "TEXT")]
        name: String,
        /// Add it disabled.
        #[arg(long)]
        disabled: bool,
        /// The options.
        #[command(flatten)]
        oidc: Box<OidcArgs>,
    },
    /// An LDAP or Active Directory directory (people sign in with the password form).
    Ldap {
        /// The name of the source.
        #[arg(long, value_name = "TEXT")]
        name: String,
        /// Add it disabled.
        #[arg(long)]
        disabled: bool,
        /// The options.
        #[command(flatten)]
        ldap: Box<LdapArgs>,
    },
    /// An SMTP server whose AUTH checks the password of a login that is an e-mail address.
    Smtp {
        /// The name of the source.
        #[arg(long, value_name = "TEXT")]
        name: String,
        /// Add it disabled.
        #[arg(long)]
        disabled: bool,
        /// The options.
        #[command(flatten)]
        smtp: Box<SmtpArgs>,
    },
}

/// The options of an LDAP source (`%s` in filters and the DN template is the login name).
#[derive(Debug, Args, Default)]
pub struct LdapArgs {
    /// Host name of the directory.
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
    /// Port (default 389, 636 for ldaps).
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,
    /// `starttls` (default), `ldaps` or `none` (clear text: only on a trusted link).
    #[arg(long, value_name = "MODE", value_parser = ["none", "starttls", "ldaps"])]
    pub security: Option<String>,
    /// Accept a certificate that does not verify (discouraged: use --ca-certificate-file).
    #[arg(long)]
    pub skip_verify: bool,
    /// Verify certificates again (undoes --skip-verify on `set-ldap`).
    #[arg(long, conflicts_with = "skip_verify")]
    pub verify: bool,
    /// Trust this certificate authority (a PEM file) besides the system's.
    #[arg(long, value_name = "PATH")]
    pub ca_certificate_file: Option<PathBuf>,
    /// `bind_dn` (default: search with the service account, bind as the person) or `simple` (bind with the DN template).
    #[arg(long, value_name = "MODE", value_parser = ["bind_dn", "simple"])]
    pub mode: Option<String>,
    /// The DN of the service account.
    #[arg(long, value_name = "DN")]
    pub bind_dn: Option<String>,
    /// Read the service account's password from this file (one line).
    #[arg(long, value_name = "PATH", conflicts_with = "bind_password_stdin")]
    pub bind_password_file: Option<PathBuf>,
    /// Read the service account's password from standard input (one line).
    #[arg(long)]
    pub bind_password_stdin: bool,
    /// Where people are searched.
    #[arg(long, value_name = "DN")]
    pub user_base: Option<String>,
    /// The filter that finds one person; %s is the login (default `(&(objectClass=inetOrgPerson)(uid=%s))`).
    #[arg(long, value_name = "FILTER")]
    pub user_filter: Option<String>,
    /// simple mode: the DN to bind with, for example `uid=%s,ou=people,dc=example,dc=org`.
    #[arg(long, value_name = "TEMPLATE")]
    pub user_dn_template: Option<String>,
    /// People matching this filter are site administrators.
    #[arg(long, value_name = "FILTER")]
    pub admin_filter: Option<String>,
    /// People matching this filter are refused.
    #[arg(long, value_name = "FILTER")]
    pub restricted_filter: Option<String>,
    /// The user name attribute (default uid).
    #[arg(long, value_name = "NAME")]
    pub attr_username: Option<String>,
    /// The full name attribute (default cn).
    #[arg(long, value_name = "NAME")]
    pub attr_full_name: Option<String>,
    /// The e-mail attribute (default mail).
    #[arg(long, value_name = "NAME")]
    pub attr_email: Option<String>,
    /// The attribute with SSH public keys.
    #[arg(long, value_name = "NAME")]
    pub attr_ssh_keys: Option<String>,
    /// The attribute with the picture (jpegPhoto); used with --sync-avatar.
    #[arg(long, value_name = "NAME")]
    pub attr_avatar: Option<String>,
    /// The attribute that identifies an entry for good (default entryUUID; objectGUID on Active Directory).
    #[arg(long, value_name = "NAME")]
    pub attr_unique_id: Option<String>,
    /// Where groups are searched (empty: no group synchronisation).
    #[arg(long, value_name = "DN")]
    pub group_base: Option<String>,
    /// Selects the groups (default `(objectClass=*)`).
    #[arg(long, value_name = "FILTER")]
    pub group_filter: Option<String>,
    /// The group attribute that lists members (default member).
    #[arg(long, value_name = "NAME")]
    pub group_member_attribute: Option<String>,
    /// The person's attribute that members are listed by (default dn).
    #[arg(long, value_name = "NAME")]
    pub group_user_attribute: Option<String>,
    /// Seconds for connecting and each operation (default 10).
    #[arg(long, value_name = "SECONDS")]
    pub timeout_secs: Option<u64>,
    /// Synchronise the accounts periodically.
    #[arg(long)]
    pub sync: bool,
    /// Do not synchronise periodically (on `set-ldap`).
    #[arg(long, conflicts_with = "sync")]
    pub no_sync: bool,
    /// Seconds between synchronisations (default 3600, at least 60).
    #[arg(long, value_name = "SECONDS")]
    pub sync_interval_secs: Option<u64>,
    /// The synchronisation keeps accounts the directory no longer has (default: it disables them).
    #[arg(long)]
    pub keep_missing: bool,
    /// The synchronisation disables accounts the directory no longer has (undoes --keep-missing).
    #[arg(long, conflicts_with = "keep_missing")]
    pub disable_missing: bool,
    /// Do not create accounts at the first sign-in.
    #[arg(long)]
    pub no_auto_register: bool,
    /// Create accounts at the first sign-in (the default).
    #[arg(long, conflicts_with = "no_auto_register")]
    pub auto_register: bool,
    /// Members of this group (cn or DN) are site administrators.
    #[arg(long, value_name = "GROUP")]
    pub admin_group: Option<String>,
    /// Only members of this group (cn or DN) may sign in.
    #[arg(long, value_name = "GROUP")]
    pub required_group: Option<String>,
    /// Put members of a group into a team: `group=organization/team` (repeat; replaces the list).
    #[arg(long = "group-map", value_name = "GROUP=ORG/TEAM", value_parser = parse_group_map)]
    pub group_maps: Vec<(String, String, String)>,
    /// Copy the directory's picture into the avatar at each sign-in.
    #[arg(long)]
    pub sync_avatar: bool,
}

impl LdapArgs {
    /// The settings the options name, and the service account's password if one was given.
    fn settings(
        &self,
        stdin: &mut dyn Read,
    ) -> Result<(serde_json::Map<String, Value>, Option<Secret>), CliError> {
        let mut map = serde_json::Map::new();
        let mut put = |key: &str, value: Option<&String>| {
            if let Some(value) = value {
                map.insert(key.to_owned(), Value::String(value.clone()));
            }
        };
        put("host", self.host.as_ref());
        put("security", self.security.as_ref());
        put("mode", self.mode.as_ref());
        put("bind_dn", self.bind_dn.as_ref());
        put("user_base", self.user_base.as_ref());
        put("user_filter", self.user_filter.as_ref());
        put("user_dn_template", self.user_dn_template.as_ref());
        put("admin_filter", self.admin_filter.as_ref());
        put("restricted_filter", self.restricted_filter.as_ref());
        put("attr_username", self.attr_username.as_ref());
        put("attr_full_name", self.attr_full_name.as_ref());
        put("attr_email", self.attr_email.as_ref());
        put("attr_ssh_keys", self.attr_ssh_keys.as_ref());
        put("attr_avatar", self.attr_avatar.as_ref());
        put("attr_unique_id", self.attr_unique_id.as_ref());
        put("group_base", self.group_base.as_ref());
        put("group_filter", self.group_filter.as_ref());
        put("group_member_attribute", self.group_member_attribute.as_ref());
        put("group_user_attribute", self.group_user_attribute.as_ref());
        put("admin_group", self.admin_group.as_ref());
        put("required_group", self.required_group.as_ref());
        if let Some(port) = self.port {
            map.insert("port".into(), json!(port));
        }
        if let Some(seconds) = self.timeout_secs {
            map.insert("timeout_secs".into(), json!(seconds));
        }
        if let Some(seconds) = self.sync_interval_secs {
            map.insert("sync_interval_secs".into(), json!(seconds));
        }
        if self.skip_verify {
            map.insert("skip_verify".into(), Value::Bool(true));
        }
        if self.verify {
            map.insert("skip_verify".into(), Value::Bool(false));
        }
        if self.sync {
            map.insert("sync_enabled".into(), Value::Bool(true));
        }
        if self.no_sync {
            map.insert("sync_enabled".into(), Value::Bool(false));
        }
        if self.keep_missing {
            map.insert("sync_disable_missing".into(), Value::Bool(false));
        }
        if self.disable_missing {
            map.insert("sync_disable_missing".into(), Value::Bool(true));
        }
        if self.no_auto_register {
            map.insert("auto_register".into(), Value::Bool(false));
        }
        if self.auto_register {
            map.insert("auto_register".into(), Value::Bool(true));
        }
        if self.sync_avatar {
            map.insert("sync_avatar".into(), Value::Bool(true));
        }
        if !self.group_maps.is_empty() {
            map.insert("group_mappings".into(), group_mappings_json(&self.group_maps));
        }
        if let Some(path) = &self.ca_certificate_file {
            let text = std::fs::read_to_string(path).map_err(|e| {
                CliError::other(format!(
                    "cannot read the certificate file {}: {e}",
                    path.display()
                ))
            })?;
            map.insert("ca_certificate".into(), Value::String(text));
        }
        let secret = if let Some(path) = &self.bind_password_file {
            let text = std::fs::read_to_string(path).map_err(|e| {
                CliError::other(format!("cannot read the password file {}: {e}", path.display()))
            })?;
            Some(one_line(&text, "the password file")?)
        } else if self.bind_password_stdin {
            let mut text = String::new();
            stdin
                .read_to_string(&mut text)
                .map_err(|e| CliError::other(format!("cannot read the password from standard input: {e}")))?;
            Some(one_line(&text, "standard input")?)
        } else {
            None
        };
        Ok((map, secret))
    }
}

/// The options of an SMTP source.
#[derive(Debug, Args, Default)]
pub struct SmtpArgs {
    /// Host name of the SMTP server.
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
    /// Port (default 587; 465 for tls, 25 for none).
    #[arg(long, value_name = "PORT")]
    pub port: Option<u16>,
    /// `start_tls` (default), `tls` or `none` (clear text: only on a trusted link).
    #[arg(long, value_name = "MODE", value_parser = ["start_tls", "tls", "none"])]
    pub security: Option<String>,
    /// Accept a certificate that does not verify (discouraged).
    #[arg(long)]
    pub skip_verify: bool,
    /// Verify certificates again (undoes --skip-verify on `set-smtp`).
    #[arg(long, conflicts_with = "skip_verify")]
    pub verify: bool,
    /// A domain whose addresses may sign in (repeat; replaces the list).
    #[arg(long = "allow-domain", value_name = "DOMAIN")]
    pub allowed_domains: Vec<String>,
    /// Do not create accounts at the first sign-in.
    #[arg(long)]
    pub no_auto_register: bool,
    /// Create accounts at the first sign-in (the default).
    #[arg(long, conflicts_with = "no_auto_register")]
    pub auto_register: bool,
}

impl SmtpArgs {
    fn settings(&self) -> serde_json::Map<String, Value> {
        let mut map = serde_json::Map::new();
        if let Some(host) = &self.host {
            map.insert("host".into(), Value::String(host.clone()));
        }
        if let Some(security) = &self.security {
            map.insert("security".into(), Value::String(security.clone()));
        }
        if let Some(port) = self.port {
            map.insert("port".into(), json!(port));
        }
        if self.skip_verify {
            map.insert("skip_verify".into(), Value::Bool(true));
        }
        if self.verify {
            map.insert("skip_verify".into(), Value::Bool(false));
        }
        if !self.allowed_domains.is_empty() {
            map.insert("allowed_domains".into(), json!(self.allowed_domains));
        }
        if self.no_auto_register {
            map.insert("auto_register".into(), Value::Bool(false));
        }
        if self.auto_register {
            map.insert("auto_register".into(), Value::Bool(true));
        }
        map
    }
}

fn group_mappings_json(maps: &[(String, String, String)]) -> Value {
    Value::Array(
        maps.iter()
            .map(|(group, organization, team)| json!({"group": group, "organization": organization, "team": team}))
            .collect(),
    )
}

/// The options of an OpenID Connect or OAuth2 source.
#[derive(Debug, Args, Default)]
pub struct OidcArgs {
    /// `generic`, `github`, `gitlab`, `google`, `microsoft`, `keycloak`, `authentik` or `oauth2`.
    #[arg(long, value_name = "NAME")]
    pub provider: Option<String>,
    /// The issuer URL (discovery is fetched from it); required for generic, keycloak and authentik.
    #[arg(long, value_name = "URL")]
    pub issuer_url: Option<String>,
    /// The tenant of the microsoft provider.
    #[arg(long, value_name = "TEXT")]
    pub tenant: Option<String>,
    /// The client id the provider gave this instance.
    #[arg(long, value_name = "TEXT")]
    pub client_id: Option<String>,
    /// Read the client secret from this file (one line).
    #[arg(long, value_name = "PATH", conflicts_with = "client_secret_stdin")]
    pub client_secret_file: Option<PathBuf>,
    /// Read the client secret from standard input (one line).
    #[arg(long)]
    pub client_secret_stdin: bool,
    /// An extra scope (repeat for more).
    #[arg(long = "scope", value_name = "SCOPE")]
    pub scopes: Vec<String>,
    /// The authorization endpoint (oauth2, or an override).
    #[arg(long, value_name = "URL")]
    pub authorization_endpoint: Option<String>,
    /// The token endpoint (oauth2, or an override).
    #[arg(long, value_name = "URL")]
    pub token_endpoint: Option<String>,
    /// The userinfo endpoint (oauth2, or an override).
    #[arg(long, value_name = "URL")]
    pub userinfo_endpoint: Option<String>,
    /// The claim with the group list (default `groups`).
    #[arg(long, value_name = "NAME")]
    pub claim_groups: Option<String>,
    /// Do not create accounts at the first sign-in.
    #[arg(long)]
    pub no_auto_register: bool,
    /// Create accounts at the first sign-in (the default; undoes --no-auto-register on `set`).
    #[arg(long, conflicts_with = "no_auto_register")]
    pub auto_register: bool,
    /// Accept addresses the provider does not call verified.
    #[arg(long)]
    pub allow_unverified_email: bool,
    /// Members of this group at the provider are site administrators.
    #[arg(long, value_name = "GROUP")]
    pub admin_group: Option<String>,
    /// Only members of this group may sign in.
    #[arg(long, value_name = "GROUP")]
    pub required_group: Option<String>,
    /// Put members of a group into a team: `group=organization/team` (repeat; replaces the list).
    #[arg(long = "group-map", value_name = "GROUP=ORG/TEAM", value_parser = parse_group_map)]
    pub group_maps: Vec<(String, String, String)>,
    /// Copy the provider's picture into the avatar at each sign-in.
    #[arg(long)]
    pub sync_avatar: bool,
}

fn parse_group_map(text: &str) -> Result<(String, String, String), String> {
    let (group, target) = text.split_once('=').ok_or("expected GROUP=ORG/TEAM")?;
    let (org, team) = target.split_once('/').ok_or("expected GROUP=ORG/TEAM")?;
    if group.is_empty() || org.is_empty() || team.is_empty() {
        return Err("expected GROUP=ORG/TEAM".to_owned());
    }
    Ok((group.to_owned(), org.to_owned(), team.to_owned()))
}

impl OidcArgs {
    /// The settings the options name, and the client secret if one was given.
    fn settings(
        &self,
        stdin: &mut dyn Read,
    ) -> Result<(serde_json::Map<String, Value>, Option<Secret>), CliError> {
        let mut map = serde_json::Map::new();
        let mut put = |key: &str, value: Option<&String>| {
            if let Some(value) = value {
                map.insert(key.to_owned(), Value::String(value.clone()));
            }
        };
        put("provider", self.provider.as_ref());
        put("issuer_url", self.issuer_url.as_ref());
        put("tenant", self.tenant.as_ref());
        put("client_id", self.client_id.as_ref());
        put("authorization_endpoint", self.authorization_endpoint.as_ref());
        put("token_endpoint", self.token_endpoint.as_ref());
        put("userinfo_endpoint", self.userinfo_endpoint.as_ref());
        put("claim_groups", self.claim_groups.as_ref());
        put("admin_group", self.admin_group.as_ref());
        put("required_group", self.required_group.as_ref());
        if !self.scopes.is_empty() {
            map.insert("scopes".into(), json!(self.scopes));
        }
        if self.no_auto_register {
            map.insert("auto_register".into(), Value::Bool(false));
        }
        if self.auto_register {
            map.insert("auto_register".into(), Value::Bool(true));
        }
        if self.allow_unverified_email {
            map.insert("require_verified_email".into(), Value::Bool(false));
        }
        if self.sync_avatar {
            map.insert("sync_avatar".into(), Value::Bool(true));
        }
        if !self.group_maps.is_empty() {
            let list: Vec<Value> = self
                .group_maps
                .iter()
                .map(|(group, organization, team)| json!({"group": group, "organization": organization, "team": team}))
                .collect();
            map.insert("group_mappings".into(), Value::Array(list));
        }
        let secret = if let Some(path) = &self.client_secret_file {
            let text = std::fs::read_to_string(path).map_err(|e| {
                CliError::other(format!(
                    "cannot read the client secret file {}: {e}",
                    path.display()
                ))
            })?;
            Some(one_line(&text, "the client secret file")?)
        } else if self.client_secret_stdin {
            let mut text = String::new();
            stdin.read_to_string(&mut text).map_err(|e| {
                CliError::other(format!("cannot read the client secret from standard input: {e}"))
            })?;
            Some(one_line(&text, "standard input")?)
        } else {
            None
        };
        Ok((map, secret))
    }
}

fn one_line(text: &str, source: &str) -> Result<Secret, CliError> {
    let one = text
        .strip_suffix('\n')
        .map_or(text, |t| t.strip_suffix('\r').unwrap_or(t));
    if one.is_empty() || one.contains('\n') {
        return Err(CliError::other(format!(
            "{source} must hold the client secret on exactly one line"
        )));
    }
    Ok(Secret::new(one))
}

/// `ferabido-cove admin mail ...`
#[derive(Debug, Subcommand)]
pub enum MailCommand {
    /// Queue a test e-mail, to check the `mail.*` settings. The running server delivers it (a stopped
    /// instance at the next start); a failure shows as a dead job (the MCP tool `list_jobs`).
    Test {
        /// The address to send the test message to.
        to: String,
    },
}

/// `ferabido-cove admin user ...`
#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// Create a user. Without --password-file or --password-stdin a random password is generated and
    /// printed once.
    Create {
        /// The user's name.
        name: String,
        /// The e-mail address.
        #[arg(long, value_name = "ADDRESS")]
        email: String,
        /// The display name.
        #[arg(long, value_name = "TEXT")]
        display_name: Option<String>,
        /// Make the user an administrator of the instance.
        #[arg(long)]
        admin: bool,
        /// Where the password comes from.
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// List users ordered by name, one page at a time.
    List {
        /// Only users whose name starts with this text.
        #[arg(long, value_name = "TEXT")]
        prefix: Option<String>,
        /// Users per page (at most 100).
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
        /// Continue after a previous page (its next cursor).
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        /// Follow the cursors and list every user.
        #[arg(long, conflicts_with = "cursor")]
        all: bool,
    },
    /// Set a user's password. Without --password-file or --password-stdin a random password is generated
    /// and printed once.
    ResetPassword {
        /// The user's name.
        name: String,
        /// Where the password comes from.
        #[command(flatten)]
        password: PasswordArgs,
    },
    /// Make a user an administrator of the instance, or with --revoke no longer one.
    SetAdmin {
        /// The user's name.
        name: String,
        /// Revoke the administrator flag instead.
        #[arg(long)]
        revoke: bool,
    },
    /// Disable a user's account: the user can no longer sign in.
    Disable {
        /// The user's name.
        name: String,
    },
    /// Enable a disabled account again.
    Enable {
        /// The user's name.
        name: String,
    },
}

/// `ferabido-cove admin token ...`
#[derive(Debug, Subcommand)]
pub enum TokenCommand {
    /// Create an access token for a user and print its value once.
    Create {
        /// The owner's name.
        user: String,
        /// The token's name, unique among the user's tokens.
        #[arg(long, value_name = "TEXT")]
        name: String,
        /// Comma-separated scopes (Gitea's names), for example `all` or `read:repository,write:issue`.
        #[arg(long, value_name = "LIST", value_parser = parse_scopes)]
        scopes: Scopes,
        /// When the token stops working (RFC 3339, for example 2027-01-31T00:00:00Z).
        #[arg(long, value_name = "TIME", value_parser = parse_time)]
        expires_at: Option<Timestamp>,
        /// The token may only read, whatever its scopes say.
        #[arg(long)]
        read_only: bool,
    },
    /// List a user's access tokens (without their values), oldest first.
    List {
        /// The owner's name.
        user: String,
        /// Tokens per page (at most 100).
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
        /// Continue after a previous page (its next cursor).
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        /// Follow the cursors and list every token.
        #[arg(long, conflicts_with = "cursor")]
        all: bool,
    },
    /// Revoke an access token: it stops working at once.
    Revoke {
        /// The token's id (`ferabido-cove admin token list <user>` shows it).
        id: TokenId,
    },
}

/// Where a password comes from. Never from an argument.
#[derive(Debug, Args)]
pub struct PasswordArgs {
    /// Read the password from this file (one trailing newline is removed).
    #[arg(long, value_name = "PATH", conflicts_with = "password_stdin")]
    pub password_file: Option<PathBuf>,
    /// Read the password from standard input (one trailing newline is removed).
    #[arg(long)]
    pub password_stdin: bool,
}

fn parse_scopes(text: &str) -> Result<Scopes, String> {
    Scopes::parse(text).map_err(|e| e.to_string())
}

fn parse_time(text: &str) -> Result<Timestamp, String> {
    text.parse::<Timestamp>()
        .map_err(|_| format!("{text:?} is not an RFC 3339 time like 2027-01-31T00:00:00Z"))
}

/// A failure of an admin command, rendered as `error: <message>` lines.
#[derive(Debug)]
pub enum CliError {
    /// The operation failed: an error of the services or of the control protocol.
    Operation(Vec<String>),
    /// Anything else: the data directory, the socket, a password file.
    Other(String),
}

impl CliError {
    fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }

    /// The lines to print after `error: `.
    pub fn lines(&self) -> Vec<String> {
        match self {
            Self::Operation(lines) => lines.clone(),
            Self::Other(message) => vec![message.clone()],
        }
    }
}

/// Runs `ferabido-cove admin ...` with the process's standard streams and returns the exit code: 0 on
/// success, 1 when the command failed (the reasons on stderr), 2 when logging cannot be set up.
pub fn main(loaded: &Loaded, args: AdminArgs) -> ExitCode {
    // Only warnings and errors unless a level was asked for: the output is for people and scripts.
    let level = match loaded.sources.get("log.level") {
        Some(Source::Default) | None => "warn".to_owned(),
        Some(_) => loaded.settings.log.level.clone(),
    };
    if let Err(e) = logging::init(&LogSettings {
        format: loaded.settings.log.format,
        level,
    }) {
        let _ = writeln!(std::io::stderr(), "error: {e}");
        return ExitCode::from(2);
    }
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "error: cannot start the async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut stdin = std::io::stdin().lock();
    let mut out = Vec::new();
    let result = runtime.block_on(run(&loaded.settings, args, &mut stdin, &mut out));
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(&out);
    let _ = stdout.flush();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let mut stderr = std::io::stderr().lock();
            for line in error.lines() {
                let _ = writeln!(stderr, "error: {line}");
            }
            ExitCode::FAILURE
        }
    }
}

/// Runs an admin command against the instance of `settings`: reads passwords from `stdin` when asked to,
/// writes the result (text, or JSON with `--json`) to `out`.
pub async fn run(
    settings: &Settings,
    args: AdminArgs,
    stdin: &mut dyn Read,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let json = args.json;
    // Inputs are read before the instance is opened: a missing password file changes nothing.
    let (op, generated) = prepare(args.command, stdin)?;
    let mut target = Target::open(settings).await?;
    let result = execute(&mut target, op, generated, json).await;
    target.close().await;
    let (output, problems) = result?;
    out.write_all(output.as_bytes())
        .map_err(|e| CliError::other(format!("cannot write the output: {e}")))?;
    if problems {
        return Err(CliError::other("problems were found (see above)"));
    }
    Ok(())
}

/// What a command does: the first operation and how to show its result.
enum Planned {
    /// One operation.
    Single(AdminOp),
    /// A list operation, repeated with each next cursor when `all` is set.
    List { op: AdminOp, all: bool },
}

/// Turns the arguments into the operation, reading or generating the password. Returns the generated
/// password, which is shown once after success.
fn prepare(command: AdminCommand, stdin: &mut dyn Read) -> Result<(Planned, Option<Secret>), CliError> {
    let single = |op| Ok((Planned::Single(op), None));
    match command {
        AdminCommand::User { command } => match command {
            UserCommand::Create {
                name,
                email,
                display_name,
                admin,
                password,
            } => {
                let (password, generated) = password_from(&password, stdin)?;
                let op = AdminOp::UserCreate {
                    name,
                    email,
                    display_name,
                    admin,
                    password: Some(password),
                };
                Ok((Planned::Single(op), generated))
            }
            UserCommand::List {
                prefix,
                limit,
                cursor,
                all,
            } => Ok((
                Planned::List {
                    op: AdminOp::UserList {
                        prefix,
                        cursor,
                        limit,
                    },
                    all,
                },
                None,
            )),
            UserCommand::ResetPassword { name, password } => {
                let (password, generated) = password_from(&password, stdin)?;
                let op = AdminOp::UserResetPassword { user: name, password };
                Ok((Planned::Single(op), generated))
            }
            UserCommand::SetAdmin { name, revoke } => single(AdminOp::UserSetAdmin {
                user: name,
                admin: !revoke,
            }),
            UserCommand::Disable { name } => single(AdminOp::UserDisable { user: name }),
            UserCommand::Enable { name } => single(AdminOp::UserEnable { user: name }),
        },
        AdminCommand::Token { command } => match command {
            TokenCommand::Create {
                user,
                name,
                scopes,
                expires_at,
                read_only,
            } => single(AdminOp::TokenCreate {
                user,
                name,
                scopes,
                expires_at,
                read_only,
            }),
            TokenCommand::List {
                user,
                limit,
                cursor,
                all,
            } => Ok((
                Planned::List {
                    op: AdminOp::TokenList { user, cursor, limit },
                    all,
                },
                None,
            )),
            TokenCommand::Revoke { id } => single(AdminOp::TokenRevoke { id }),
        },
        AdminCommand::Mail { command } => match command {
            MailCommand::Test { to } => single(AdminOp::MailTest { to }),
        },
        AdminCommand::Backup { file } => {
            // The server writes the file: it needs an absolute path, which is relative to this process.
            let file = std::path::absolute(&file)
                .map_err(|e| CliError::other(format!("{}: {e}", file.display())))?;
            let file = file
                .to_str()
                .ok_or_else(|| CliError::other("the path is not valid UTF-8"))?
                .to_owned();
            single(AdminOp::Backup { file })
        }
        AdminCommand::Doctor { repair } => single(AdminOp::Doctor { repair }),
        AdminCommand::Maintain { task, repository } => single(AdminOp::Maintain {
            task: task.replace('-', "_"),
            repository,
        }),
        AdminCommand::Check { repository } => single(AdminOp::CheckRepository { repository }),
        AdminCommand::GiteaImport {
            data_dir,
            database,
            dry_run,
        } => {
            let abs = |p: &std::path::Path| -> Result<String, CliError> {
                std::fs::canonicalize(p)
                    .map_err(|e| CliError::other(format!("cannot read {}: {e}", p.display())))?
                    .to_str()
                    .map(str::to_owned)
                    .ok_or_else(|| CliError::other("the path is not valid UTF-8"))
            };
            single(AdminOp::GiteaImport {
                data_dir: abs(&data_dir)?,
                database: database.as_deref().map(abs).transpose()?,
                dry_run,
            })
        }
        AdminCommand::Repo {
            command:
                RepoCommand::Adopt {
                    source,
                    tree,
                    owner,
                    name,
                    mode,
                    visibility,
                },
        } => {
            let source = std::fs::canonicalize(&source)
                .map_err(|e| CliError::other(format!("cannot read {}: {e}", source.display())))?
                .to_str()
                .ok_or_else(|| CliError::other("the path is not valid UTF-8"))?
                .to_owned();
            single(AdminOp::RepoAdopt {
                source,
                tree,
                owner,
                name,
                mode,
                visibility,
            })
        }
        AdminCommand::Auth { command } => match command {
            AuthCommand::List => single(AdminOp::AuthList),
            AuthCommand::Show { id } => single(AdminOp::AuthShow { id }),
            AuthCommand::Add {
                kind: AuthAddKind::Oidc { name, disabled, oidc },
            } => {
                let (settings, secret) = oidc.settings(stdin)?;
                single(AdminOp::AuthAdd {
                    kind: "oidc".to_owned(),
                    name,
                    enabled: !disabled,
                    settings,
                    secret,
                })
            }
            AuthCommand::Add {
                kind: AuthAddKind::Ldap { name, disabled, ldap },
            } => {
                let (settings, secret) = ldap.settings(stdin)?;
                single(AdminOp::AuthAdd {
                    kind: "ldap".to_owned(),
                    name,
                    enabled: !disabled,
                    settings,
                    secret,
                })
            }
            AuthCommand::Add {
                kind: AuthAddKind::Smtp { name, disabled, smtp },
            } => single(AdminOp::AuthAdd {
                kind: "smtp".to_owned(),
                name,
                enabled: !disabled,
                settings: smtp.settings(),
                secret: None,
            }),
            AuthCommand::SetLdap { id, name, ldap } => {
                let (settings, secret) = ldap.settings(stdin)?;
                single(AdminOp::AuthSet {
                    id,
                    name,
                    enabled: None,
                    settings,
                    secret,
                })
            }
            AuthCommand::SetSmtp { id, name, smtp } => single(AdminOp::AuthSet {
                id,
                name,
                enabled: None,
                settings: smtp.settings(),
                secret: None,
            }),
            AuthCommand::Sync { id } => single(AdminOp::AuthSync { id }),
            AuthCommand::Set { id, name, oidc } => {
                let (settings, secret) = oidc.settings(stdin)?;
                single(AdminOp::AuthSet {
                    id,
                    name,
                    enabled: None,
                    settings,
                    secret,
                })
            }
            AuthCommand::Enable { id } => single(AdminOp::AuthSet {
                id,
                name: None,
                enabled: Some(true),
                settings: serde_json::Map::new(),
                secret: None,
            }),
            AuthCommand::Disable { id } => single(AdminOp::AuthSet {
                id,
                name: None,
                enabled: Some(false),
                settings: serde_json::Map::new(),
                secret: None,
            }),
            AuthCommand::Order { ids } => single(AdminOp::AuthOrder { ids }),
            AuthCommand::Test { id } => single(AdminOp::AuthTest { id }),
            AuthCommand::Remove { id } => single(AdminOp::AuthRemove { id }),
            AuthCommand::LocalPasswords { state } => single(AdminOp::AuthLocalPasswords {
                disabled: state == "off",
            }),
        },
    }
}

/// The password from a file or standard input, or a generated one (also returned as the second value).
fn password_from(args: &PasswordArgs, stdin: &mut dyn Read) -> Result<(Secret, Option<Secret>), CliError> {
    let (text, source) = if let Some(path) = &args.password_file {
        let text = std::fs::read_to_string(path)
            .map_err(|e| CliError::other(format!("cannot read the password file {}: {e}", path.display())))?;
        (text, "the password file")
    } else if args.password_stdin {
        let mut text = String::new();
        stdin
            .read_to_string(&mut text)
            .map_err(|e| CliError::other(format!("cannot read the password from standard input: {e}")))?;
        (text, "standard input")
    } else {
        let generated = generate_password()?;
        return Ok((generated.clone(), Some(generated)));
    };
    let one = text
        .strip_suffix('\n')
        .map_or(text.as_str(), |t| t.strip_suffix('\r').unwrap_or(t));
    if one.contains('\n') {
        return Err(CliError::other(format!(
            "{source} has more than one line; the password must be a single line"
        )));
    }
    Ok((Secret::new(one), None))
}

/// The length of a generated password: 24 characters of 62 are about 143 bits.
const GENERATED_PASSWORD_LEN: usize = 24;

/// A random password of ASCII letters and digits from the system's random source.
fn generate_password() -> Result<Secret, CliError> {
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut password = String::with_capacity(GENERATED_PASSWORD_LEN);
    let mut bytes = [0u8; 64];
    while password.len() < GENERATED_PASSWORD_LEN {
        getrandom::fill(&mut bytes)
            .map_err(|e| CliError::other(format!("no random bytes for a password: {e}")))?;
        for byte in bytes {
            // 248 = 4 * 62: larger bytes are skipped, so every character is equally likely.
            if byte < 248 && password.len() < GENERATED_PASSWORD_LEN {
                password.push(char::from(ALPHABET[usize::from(byte % 62)]));
            }
        }
    }
    Ok(Secret::new(password))
}

/// Where the operations run: in this process on a stopped instance, or in the running server.
enum Target {
    Local {
        store: Store,
        ctx: Ctx,
        _data_dir: DataDir,
    },
    Remote(ControlClient),
}

impl Target {
    async fn open(settings: &Settings) -> Result<Target, CliError> {
        let path = &settings.data_dir;
        if !path.exists() {
            return Err(CliError::other(format!(
                "the data directory {} does not exist; start the server once, or pass --data-dir",
                path.display()
            )));
        }
        match DataDir::open(path) {
            Ok(data_dir) => Self::open_local(settings, data_dir).await,
            Err(DataDirError::Locked(_)) => {
                let socket = control::socket_path(path);
                let client = ControlClient::connect(&socket).await.map_err(|e| {
                    CliError::other(format!(
                        "a running ferabido-cove instance is using {}, but its control socket {} cannot be reached: {e}",
                        path.display(),
                        socket.display()
                    ))
                })?;
                Ok(Target::Remote(client))
            }
            Err(e) => Err(CliError::other(e.to_string())),
        }
    }

    async fn open_local(settings: &Settings, data_dir: DataDir) -> Result<Target, CliError> {
        let options =
            crate::app::store_options(settings, &data_dir).map_err(|e| CliError::other(e.to_string()))?;
        let store = Store::open(options)
            .await
            .map_err(|e| CliError::other(chain(&e)))?;
        if let Some(backup) = &store.migration_report().backup {
            let _ = writeln!(
                std::io::stderr(),
                "database migrated to schema version {} (copy before: {})",
                store.migration_report().schema_version,
                backup.display()
            );
        }
        // The git executor lives inside the context's repository storage; the CLI does not close it.
        match app::build_ctx(
            settings,
            &data_dir,
            &store,
            settings.http.listen,
            None,
            None,
            crate::app::Connectors::default(),
        )
        .await
        {
            Ok((ctx, _git)) => Ok(Target::Local {
                store,
                ctx,
                _data_dir: data_dir,
            }),
            Err(e) => {
                store.close().await;
                Err(CliError::other(format!(
                    "cannot set up the services: {}",
                    chain(&e)
                )))
            }
        }
    }

    async fn call(&mut self, op: AdminOp) -> Result<Result<AdminOutput, ErrorBody>, CliError> {
        match self {
            Target::Local { ctx, .. } => Ok(ops::execute(ctx, op).await),
            Target::Remote(client) => client
                .call(op)
                .await
                .map_err(|e| CliError::other(format!("the control socket failed: {e}"))),
        }
    }

    async fn close(self) {
        if let Target::Local { store, ctx, .. } = self {
            if tokio::time::timeout(Duration::from_secs(30), ctx.events().wait_idle())
                .await
                .is_err()
            {
                tracing::warn!("event subscribers still running when the command ended");
            }
            store.close().await;
        }
    }
}

/// Runs the planned operation(s) and renders the result.
async fn execute(
    target: &mut Target,
    planned: Planned,
    generated: Option<Secret>,
    json: bool,
) -> Result<(String, bool), CliError> {
    match planned {
        Planned::Single(op) => {
            let output = call(target, op.clone()).await?;
            let problems = matches!(output, AdminOutput::Report { problems: true, .. });
            Ok((render(&op, output, generated.as_ref(), json), problems))
        }
        Planned::List { op, all } => {
            let mut output = call(target, op.clone()).await?;
            if all {
                while let Some(next) = next_page(&op, &output) {
                    let page = call(target, next).await?;
                    output = append_page(output, page);
                }
            }
            Ok((render(&op, output, None, json), false))
        }
    }
}

/// The list operation for the page after `output`, if there is one.
fn next_page(op: &AdminOp, output: &AdminOutput) -> Option<AdminOp> {
    match (op, output) {
        (AdminOp::UserList { prefix, limit, .. }, AdminOutput::Users(page)) => {
            page.next_cursor.as_ref().map(|cursor| AdminOp::UserList {
                prefix: prefix.clone(),
                cursor: Some(cursor.clone()),
                limit: *limit,
            })
        }
        (AdminOp::TokenList { user, limit, .. }, AdminOutput::Tokens(page)) => {
            page.next_cursor.as_ref().map(|cursor| AdminOp::TokenList {
                user: user.clone(),
                cursor: Some(cursor.clone()),
                limit: *limit,
            })
        }
        _ => None,
    }
}

/// The items of `page` after those of `output`, with the cursor of `page`.
fn append_page(output: AdminOutput, page: AdminOutput) -> AdminOutput {
    match (output, page) {
        (AdminOutput::Users(mut all), AdminOutput::Users(page)) => {
            all.users.extend(page.users);
            all.next_cursor = page.next_cursor;
            AdminOutput::Users(all)
        }
        (AdminOutput::Tokens(mut all), AdminOutput::Tokens(page)) => {
            all.tokens.extend(page.tokens);
            all.next_cursor = page.next_cursor;
            AdminOutput::Tokens(all)
        }
        (_, other) => other,
    }
}

async fn call(target: &mut Target, op: AdminOp) -> Result<AdminOutput, CliError> {
    match target.call(op.clone()).await? {
        Ok(output) => Ok(output),
        Err(error) => Err(CliError::Operation(describe(&op, &error))),
    }
}

// ---------------------------------------------------------------------------------------------------------
// Output

fn render(op: &AdminOp, output: AdminOutput, generated: Option<&Secret>, json: bool) -> String {
    if json {
        let mut value = json_output(output);
        if let (Some(password), Value::Object(map)) = (generated, &mut value) {
            map.insert("password".into(), Value::String(password.expose().to_owned()));
        }
        let mut text = serde_json::to_string_pretty(&value).unwrap_or_default();
        text.push('\n');
        return text;
    }
    // The secrets come last: the password, then the bootstrap token (docs/concept/07).
    let token = match &output {
        AdminOutput::UserCreated(created) => created.token.clone(),
        _ => None,
    };
    let mut text = text_output(op, output);
    if let Some(password) = generated {
        text.push_str(&format!("password (shown once): {}\n", password.expose()));
    }
    if let Some(token) = token {
        text.push_str(&format!("access token (shown once): {}\n", token.secret.expose()));
    }
    text
}

fn json_output(output: AdminOutput) -> Value {
    match output {
        AdminOutput::UserCreated(created) => serde_json::to_value(created).unwrap_or_default(),
        AdminOutput::User(user) => json!({ "user": user }),
        AdminOutput::Users(page) => serde_json::to_value(page).unwrap_or_default(),
        AdminOutput::PasswordSet { user } => json!({ "user": user }),
        AdminOutput::TokenCreated(created) => serde_json::to_value(created).unwrap_or_default(),
        AdminOutput::Tokens(page) => serde_json::to_value(page).unwrap_or_default(),
        AdminOutput::TokenRevoked { id } => json!({ "revoked": id }),
        AdminOutput::MailQueued { to } => json!({ "queued": to }),
        AdminOutput::AuthSources { sources } => json!({ "sources": sources }),
        AdminOutput::AuthSource { source } => json!({ "source": source }),
        AdminOutput::AuthTested { id, ok, message } => json!({ "id": id, "ok": ok, "message": message }),
        AdminOutput::AuthSynced { id, ok, message } => json!({ "id": id, "ok": ok, "message": message }),
        AdminOutput::AuthRemoved { id } => json!({ "removed": id }),
        AdminOutput::LocalPasswords { disabled } => json!({ "local_passwords_disabled": disabled }),
        AdminOutput::Report { data, .. } => data,
    }
}

fn text_output(op: &AdminOp, output: AdminOutput) -> String {
    match (op, output) {
        (_, AdminOutput::UserCreated(created)) => {
            let admin = if created.user.is_admin == Some(true) {
                " (administrator)"
            } else {
                ""
            };
            format!("user {} created{admin}\n", created.user.name)
        }
        (AdminOp::UserSetAdmin { .. }, AdminOutput::User(user)) => {
            if user.is_admin == Some(true) {
                format!("{} is an administrator\n", user.name)
            } else {
                format!("{} is not an administrator\n", user.name)
            }
        }
        (AdminOp::UserDisable { .. }, AdminOutput::User(user)) => format!("user {} is disabled\n", user.name),
        (AdminOp::UserEnable { .. }, AdminOutput::User(user)) => format!("user {} is enabled\n", user.name),
        (_, AdminOutput::User(user)) => format!("user {}\n", user.name),
        (_, AdminOutput::Users(page)) => {
            let mut text = users_table(&page.users);
            if let Some(cursor) = page.next_cursor {
                text.push_str(&format!("more: --cursor {cursor}\n"));
            }
            text
        }
        (_, AdminOutput::PasswordSet { user }) => format!("password of {user} set\n"),
        (_, AdminOutput::TokenCreated(created)) => {
            let token = &created.token;
            format!(
                "access token {} ({}) created, scopes {}\naccess token (shown once): {}\n",
                token.id,
                token.name,
                token.scopes,
                created.secret.expose()
            )
        }
        (_, AdminOutput::Tokens(page)) => {
            let mut text = tokens_table(&page.tokens);
            if let Some(cursor) = page.next_cursor {
                text.push_str(&format!("more: --cursor {cursor}\n"));
            }
            text
        }
        (_, AdminOutput::TokenRevoked { id }) => format!("access token {id} revoked\n"),
        (_, AdminOutput::MailQueued { to }) => {
            format!("test message to {to} queued; the server delivers it within seconds\n")
        }
        (_, AdminOutput::AuthSources { sources }) => {
            if sources.is_empty() {
                return "no authentication sources\n".to_owned();
            }
            let rows = sources
                .iter()
                .map(|s| {
                    vec![
                        s.id.to_string(),
                        s.name.clone(),
                        s.kind.clone(),
                        s.config
                            .get("provider")
                            .or_else(|| s.config.get("host"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        yes_no(Some(s.enabled)),
                        s.linked_accounts.to_string(),
                        s.last_test.as_ref().map_or("-".to_owned(), |(ok, _)| {
                            if *ok { "ok" } else { "failed" }.to_owned()
                        }),
                    ]
                })
                .collect::<Vec<_>>();
            table(
                &[
                    "ID",
                    "NAME",
                    "KIND",
                    "PROVIDER OR HOST",
                    "ENABLED",
                    "LINKED",
                    "TEST",
                ],
                &rows,
            )
        }
        (op, AdminOutput::AuthSource { source }) => {
            let verb = match op {
                AdminOp::AuthAdd { .. } => "added",
                AdminOp::AuthSet {
                    enabled: Some(true), ..
                } => "enabled",
                AdminOp::AuthSet {
                    enabled: Some(false), ..
                } => "disabled",
                AdminOp::AuthSet { .. } => "changed",
                _ => "",
            };
            let mut text = if verb.is_empty() {
                String::new()
            } else {
                format!("authentication source {} ({}) {verb}\n", source.id, source.name)
            };
            text.push_str(&format!(
                "id {}\nname {}\nkind {}\nenabled {}\nlinked accounts {}\n",
                source.id,
                source.name,
                source.kind,
                yes_no(Some(source.enabled)),
                source.linked_accounts
            ));
            if let Some(url) = &source.callback_url {
                text.push_str(&format!("redirect URL (register it at the provider) {url}\n"));
            }
            if let Some((ok, message)) = &source.last_sync {
                text.push_str(&format!(
                    "last synchronisation {}: {message}\n",
                    if *ok { "ok" } else { "failed" }
                ));
            }
            if let Some((ok, message)) = &source.last_test {
                text.push_str(&format!(
                    "last test {}: {message}\n",
                    if *ok { "ok" } else { "failed" }
                ));
            }
            if let Value::Object(map) = &source.config {
                for (key, value) in map {
                    if key != "kind" && !value.is_null() {
                        text.push_str(&format!("  {key}: {value}\n"));
                    }
                }
            }
            text
        }
        (_, AdminOutput::AuthTested { id, ok, message }) => {
            format!(
                "source {id}: {} - {message}\n",
                if ok {
                    "the connection works"
                } else {
                    "the connection failed"
                }
            )
        }
        (_, AdminOutput::AuthSynced { id, ok, message }) => {
            format!(
                "source {id}: {} - {message}\n",
                if ok {
                    "synchronised"
                } else {
                    "the synchronisation failed"
                }
            )
        }
        (_, AdminOutput::AuthRemoved { id }) => format!("authentication source {id} deleted\n"),
        (_, AdminOutput::Report { text, .. }) => text,
        (_, AdminOutput::LocalPasswords { disabled }) => {
            if disabled {
                "local passwords are off (site administrators keep theirs as a fallback)\n".to_owned()
            } else {
                "local passwords are on\n".to_owned()
            }
        }
    }
}

fn users_table(users: &[UserInfo]) -> String {
    if users.is_empty() {
        return "no users\n".to_owned();
    }
    let rows = users
        .iter()
        .map(|u| {
            vec![
                u.id.to_string(),
                u.name.clone(),
                u.email.clone().unwrap_or_default(),
                yes_no(u.is_admin),
                u.state
                    .map(|s| {
                        serde_json::to_value(s)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                    })
                    .unwrap_or_default()
                    .unwrap_or_default(),
                u.display_name.clone(),
            ]
        })
        .collect::<Vec<_>>();
    table(&["ID", "NAME", "EMAIL", "ADMIN", "STATE", "DISPLAY NAME"], &rows)
}

fn tokens_table(tokens: &[TokenView]) -> String {
    if tokens.is_empty() {
        return "no access tokens\n".to_owned();
    }
    let time = |t: Option<Timestamp>| t.map_or_else(|| "-".to_owned(), |t| t.to_string());
    let rows = tokens
        .iter()
        .map(|t| {
            vec![
                t.id.to_string(),
                t.name.clone(),
                format!("{}...", t.prefix),
                t.scopes.to_string(),
                yes_no(Some(t.read_only)),
                time(t.expires_at),
                time(t.last_used_at),
            ]
        })
        .collect::<Vec<_>>();
    table(
        &[
            "ID",
            "NAME",
            "PREFIX",
            "SCOPES",
            "READ-ONLY",
            "EXPIRES",
            "LAST USED",
        ],
        &rows,
    )
}

fn yes_no(flag: Option<bool>) -> String {
    match flag {
        Some(true) => "yes".to_owned(),
        Some(false) => "no".to_owned(),
        None => "-".to_owned(),
    }
}

/// Columns padded to their widest cell, two spaces apart; the last column is not padded.
fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut text = String::new();
    let mut line = |cells: &mut dyn Iterator<Item = &str>| {
        let mut out = String::new();
        for (i, cell) in cells.enumerate() {
            if i + 1 == widths.len() {
                out.push_str(cell);
            } else {
                out.push_str(&format!("{cell:<width$}  ", width = widths[i]));
            }
        }
        text.push_str(out.trim_end());
        text.push('\n');
    };
    line(&mut header.iter().copied());
    for row in rows {
        line(&mut row.iter().map(String::as_str));
    }
    text
}

// ---------------------------------------------------------------------------------------------------------
// Error messages: the codes of the services and the control protocol in English.

/// The English message lines for an error of `op`.
pub fn describe(op: &AdminOp, error: &ErrorBody) -> Vec<String> {
    let user = op_user(op);
    match error.code.as_str() {
        "not_found" => vec![match op {
            AdminOp::TokenRevoke { id } => format!("access token {id} does not exist"),
            AdminOp::AuthShow { id }
            | AdminOp::AuthSet { id, .. }
            | AdminOp::AuthRemove { id }
            | AdminOp::AuthTest { id }
            | AdminOp::AuthSync { id } => format!("authentication source {id} does not exist"),
            _ => format!("user {} does not exist", user.unwrap_or("?")),
        }],
        "conflict" => vec![conflict_message(op, error.conflict.as_deref())],
        "invalid" if !error.fields.is_empty() => error
            .fields
            .iter()
            .map(|f| field_message(op, &f.field, &f.code))
            .collect(),
        "invalid" => vec!["the input is invalid".to_owned()],
        "forbidden" => vec![match (op, &error.message) {
            (_, Some(message)) => message.clone(),
            (AdminOp::TokenCreate { user, .. }, None) => {
                format!("user {user} is disabled; enable the account first")
            }
            _ => "not permitted".to_owned(),
        }],
        "unauthenticated" => vec!["not permitted without signing in".to_owned()],
        "rate_limited" => vec![format!(
            "too many attempts; try again in {} seconds",
            error.retry_after_secs.unwrap_or(1)
        )],
        "deadline_exceeded" => vec!["the operation took too long and was stopped; try again".to_owned()],
        "internal" => vec!["internal error; the server's log has the cause".to_owned()],
        ops::BAD_REQUEST => vec![format!(
            "the server did not understand the request: {}",
            error.message.as_deref().unwrap_or("no details")
        )],
        ops::UNSUPPORTED_VERSION => vec![format!(
            "{}; use the ferabido-cove binary of the running instance",
            error
                .message
                .as_deref()
                .unwrap_or("the server speaks another control protocol version")
        )],
        other => vec![format!("failed: {other}")],
    }
}

/// The user an operation is about.
fn op_user(op: &AdminOp) -> Option<&str> {
    match op {
        AdminOp::UserCreate { name, .. } => Some(name),
        AdminOp::UserResetPassword { user, .. }
        | AdminOp::UserSetAdmin { user, .. }
        | AdminOp::UserDisable { user }
        | AdminOp::UserEnable { user }
        | AdminOp::TokenCreate { user, .. }
        | AdminOp::TokenList { user, .. } => Some(user),
        _ => None,
    }
}

fn conflict_message(op: &AdminOp, code: Option<&str>) -> String {
    match (code, op) {
        (Some("name_taken"), AdminOp::TokenCreate { user, name, .. }) => {
            format!("user {user} has an access token named {name:?} already")
        }
        (Some("name_taken"), AdminOp::UserCreate { name, .. }) => format!("the name {name} is taken"),
        (Some("email_taken"), AdminOp::UserCreate { email, .. }) => {
            format!("the e-mail address {email} belongs to another user")
        }
        (Some("email_taken"), _) => "the e-mail address belongs to another user".to_owned(),
        (Some("mail_disabled"), _) => "the instance sends no e-mail (set mail.enabled)".to_owned(),
        (Some("name_taken"), AdminOp::AuthAdd { name, .. }) => {
            format!("an authentication source named {name:?} exists already")
        }
        (Some("last_sign_in_method"), _) => {
            "local passwords are off and this would leave no enabled authentication source; \
             switch local passwords on first"
                .to_owned()
        }
        (Some("source_in_use"), _) => "accounts without a password or passkey can sign in only through this \
             source; give them another way first"
            .to_owned(),
        (Some("no_http_client"), _) => {
            "the instance has no HTTP client for authentication sources".to_owned()
        }
        (Some("no_directory_client"), _) => {
            "the instance has no LDAP or SMTP client for authentication sources".to_owned()
        }
        (Some("limit_reached"), _) => "the limit is reached".to_owned(),
        (Some("last_admin"), _) => "this would leave the instance without an active administrator".to_owned(),
        (Some("admin_exists"), _) => "the instance has an administrator already".to_owned(),
        (Some("already_exists"), _) => "it exists already".to_owned(),
        (Some("reference_conflict"), _) => "it is still referenced".to_owned(),
        (Some(other), _) => format!("conflict: {other}"),
        (None, _) => "conflict with the current state".to_owned(),
    }
}

fn field_message(op: &AdminOp, field: &str, code: &str) -> String {
    let token = matches!(op, AdminOp::TokenCreate { .. });
    let (what, max) = match field {
        "name" if token => (
            "the token name",
            Some((cove_core::tokens::TOKEN_NAME_MAX_LEN, "characters")),
        ),
        "name" => ("the name", Some((NAME_MAX_LEN, "characters"))),
        "email" | "to" => ("the e-mail address", Some((EMAIL_MAX_LEN, "bytes"))),
        "display_name" => ("the display name", Some((DISPLAY_NAME_MAX_LEN, "characters"))),
        "password" | "new" => ("the password", Some((PASSWORD_MAX_LEN, "characters"))),
        "scopes" => ("the scopes", None),
        "client_id" => ("the client id", None),
        "issuer_url" => ("the issuer URL", None),
        "authorization_endpoint" => ("the authorization endpoint", None),
        "token_endpoint" => ("the token endpoint", None),
        "userinfo_endpoint" => ("the userinfo endpoint", None),
        "group_mappings" => ("the group mappings", None),
        "kind" => ("the kind", None),
        "order" => ("the order", None),
        "settings" => ("the settings", None),
        "expires_at" => ("the expiry", None),
        "cursor" => ("the cursor", None),
        "user" => ("the user", None),
        "repositories" => ("the repositories", None),
        other => (other, None),
    };
    match code {
        "required" => format!("{what} is required"),
        "too_long" => match max {
            Some((max, unit)) => format!("{what} is too long (at most {max} {unit})"),
            None => format!("{what} is too long"),
        },
        "too_short" if what == "the password" => {
            format!("the password is too short (at least {PASSWORD_MIN_LEN} characters)")
        }
        "too_short" => format!("{what} is too short"),
        "too_common" => "the password is one of the most common passwords; choose another".to_owned(),
        "reserved" => format!("{what} is reserved"),
        "in_the_past" => format!("{what} lies in the past"),
        "incorrect" => format!("{what} is incorrect"),
        "out_of_range" => format!("{what} is out of range"),
        "not_implemented" => format!("{what} is not implemented yet"),
        "unknown" => format!("{what} names something that does not exist"),
        "invalid" => match field {
            "name" if !token => "the name may contain only ASCII letters, digits, '-', '_' and '.', and \
                                 must start with a letter or digit"
                .to_owned(),
            "email" => "the e-mail address is not valid".to_owned(),
            "cursor" => "the cursor is not valid; pass the one printed after the previous page".to_owned(),
            _ => format!("{what} is not valid"),
        },
        other => format!("{what}: {other}"),
    }
}

/// `message: cause: cause ...`
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_come_from_a_file_or_stdin_with_one_newline_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("pw");
        std::fs::write(&file, "correct horse battery\r\n").unwrap();
        let args = PasswordArgs {
            password_file: Some(file.clone()),
            password_stdin: false,
        };
        let (password, generated) = password_from(&args, &mut std::io::empty()).unwrap();
        assert_eq!(password.expose(), "correct horse battery");
        assert!(generated.is_none());

        let args = PasswordArgs {
            password_file: None,
            password_stdin: true,
        };
        let (password, _) = password_from(&args, &mut "s3cret phrase \n".as_bytes()).unwrap();
        assert_eq!(password.expose(), "s3cret phrase ");
        let err = password_from(&args, &mut "one\ntwo\n".as_bytes()).unwrap_err();
        assert!(err.lines()[0].contains("more than one line"), "{err:?}");

        std::fs::remove_file(&file).unwrap();
        let args = PasswordArgs {
            password_file: Some(file),
            password_stdin: false,
        };
        let err = password_from(&args, &mut std::io::empty()).unwrap_err();
        assert!(
            err.lines()[0].starts_with("cannot read the password file"),
            "{err:?}"
        );
    }

    #[test]
    fn generated_passwords_are_long_and_differ() {
        let args = PasswordArgs {
            password_file: None,
            password_stdin: false,
        };
        let (a, shown) = password_from(&args, &mut std::io::empty()).unwrap();
        assert_eq!(shown.as_ref(), Some(&a));
        let (b, _) = password_from(&args, &mut std::io::empty()).unwrap();
        assert_eq!(a.expose().len(), GENERATED_PASSWORD_LEN);
        assert!(a.expose().bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }

    #[test]
    fn tables_align_their_columns() {
        let text = table(
            &["ID", "NAME"],
            &[vec!["1".into(), "alice".into()], vec!["12".into(), "b".into()]],
        );
        assert_eq!(text, "ID  NAME\n1   alice\n12  b\n");
    }

    #[test]
    fn errors_become_english_messages() {
        let op = AdminOp::UserCreate {
            name: "alice".into(),
            email: "a@example.com".into(),
            display_name: None,
            admin: false,
            password: None,
        };
        let body = |code: &str, conflict: Option<&str>, fields: &[(&str, &str)]| ErrorBody {
            code: code.into(),
            conflict: conflict.map(Into::into),
            fields: fields
                .iter()
                .map(|(f, c)| ops::FieldErrorBody {
                    field: (*f).into(),
                    code: (*c).into(),
                })
                .collect(),
            retry_after_secs: None,
            message: None,
        };
        assert_eq!(
            describe(&op, &body("conflict", Some("name_taken"), &[])),
            ["the name alice is taken"]
        );
        assert_eq!(
            describe(
                &op,
                &body(
                    "invalid",
                    None,
                    &[("email", "invalid"), ("password", "too_short")]
                )
            ),
            [
                "the e-mail address is not valid",
                "the password is too short (at least 8 characters)"
            ]
        );
        let disable = AdminOp::UserDisable { user: "bob".into() };
        assert_eq!(
            describe(&disable, &body("not_found", None, &[])),
            ["user bob does not exist"]
        );
        assert_eq!(
            describe(&disable, &body("conflict", Some("last_admin"), &[])),
            ["this would leave the instance without an active administrator"]
        );
    }
}
