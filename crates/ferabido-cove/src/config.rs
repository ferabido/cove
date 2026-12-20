//! Settings of an instance (E01.6).
//!
//! Layers, later ones win: built-in defaults, an optional `config.toml`, environment variables `COVE_*`,
//! command line flags. Nothing is required: the defaults start a server on `0.0.0.0:3000` with `./data`.
//!
//! The types below are the contract the other modules build on. [`Settings::load`] merges the layers and
//! records the source of every value (`ferabido-cove config show`). [`KEYS`] describes every key; the page
//! `docs/config.md` is generated from it ([`docs_markdown`]) and a test keeps it in sync with the structs.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Every setting of an instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Public URL of the instance, used in links and clone URLs. Derived from the listen address when
    /// not set.
    pub base_url: Option<String>,
    /// Directory that holds everything the instance owns (database, repositories, keys, caches).
    pub data_dir: PathBuf,
    /// Logging.
    pub log: LogSettings,
    /// The HTTP server.
    pub http: HttpSettings,
    /// Interfaces switched on.
    pub interfaces: InterfaceSettings,
    /// The MCP server.
    pub mcp: McpSettings,
    /// Periodic purges.
    pub maintenance: MaintenanceSettings,
    /// The cache of last commits per directory entry (E07.6).
    pub last_commits: LastCommitSettings,
    /// Background jobs (E01.11).
    pub jobs: JobsSettings,
    /// Outgoing e-mail (E13.3).
    pub mail: MailSettings,
    /// Webhooks (E12.1).
    pub webhooks: WebhookSettings,
    /// Mirrors and imports (M36).
    pub mirrors: MirrorSettings,
    /// Git LFS (M38).
    pub lfs: LfsSettings,
    /// Where attachments, packages, LFS objects and artifacts are stored (M47).
    pub storage: StorageSettings,
    /// Git serving (E06).
    pub git: GitSettings,
    /// The built-in SSH server (E06.7).
    pub ssh: SshSettings,
    /// Rate limiting (E20.1).
    pub rate_limit: RateLimitSettings,
    /// Security headers and user content (E20.3).
    pub security: SecuritySettings,
    /// Sign-in methods beyond the password (M39).
    pub auth: AuthSettings,
    /// Defaults of the user interface (E08.11).
    pub ui: UiSettings,
    /// The first administrator, created at start (for containers).
    pub bootstrap: BootstrapSettings,
    /// The metrics endpoint (E14.7).
    pub metrics: MetricsSettings,
    /// Which database the instance runs on (E14.15).
    pub database: DatabaseSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: None,
            data_dir: PathBuf::from("./data"),
            log: LogSettings::default(),
            http: HttpSettings::default(),
            interfaces: InterfaceSettings::default(),
            mcp: McpSettings::default(),
            maintenance: MaintenanceSettings::default(),
            last_commits: LastCommitSettings::default(),
            jobs: JobsSettings::default(),
            mail: MailSettings::default(),
            webhooks: WebhookSettings::default(),
            mirrors: MirrorSettings::default(),
            lfs: LfsSettings::default(),
            storage: StorageSettings::default(),
            git: GitSettings::default(),
            ssh: SshSettings::default(),
            rate_limit: RateLimitSettings::default(),
            security: SecuritySettings::default(),
            auth: AuthSettings::default(),
            ui: UiSettings::default(),
            bootstrap: BootstrapSettings::default(),
            metrics: MetricsSettings::default(),
            database: DatabaseSettings::default(),
        }
    }
}

/// Logging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogSettings {
    /// Output format.
    pub format: LogFormat,
    /// Filter in the syntax of `tracing_subscriber::EnvFilter`, for example `info` or
    /// `info,cove_store=debug`.
    pub level: String,
}

impl Default for LogSettings {
    fn default() -> Self {
        Self {
            format: LogFormat::Text,
            level: "info".to_owned(),
        }
    }
}

/// Output format of the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Human-readable lines.
    #[default]
    Text,
    /// One JSON object per line.
    Json,
}

/// The HTTP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpSettings {
    /// Address and port to listen on.
    pub listen: SocketAddr,
    /// Longest time a request may take, in seconds, before it is answered with 503. Streaming git
    /// transfers set their own limits.
    pub request_timeout_secs: u64,
    /// Longest time, in seconds, a shutdown waits for requests in flight before it closes them.
    pub shutdown_grace_secs: u64,
    /// Reverse proxies whose `X-Forwarded-For` / `Forwarded` headers are believed, as addresses or CIDR
    /// ranges (`10.0.0.0/8`, `192.0.2.7`, `fd00::/8`). Empty: the socket address is the client.
    pub trusted_proxies: Vec<String>,
    /// The certificate chain (PEM) for built-in HTTPS; with `tls_key_file`.
    pub tls_cert_file: Option<PathBuf>,
    /// The private key (PEM) for built-in HTTPS; with `tls_cert_file`.
    pub tls_key_file: Option<PathBuf>,
    /// Seconds between two looks at the certificate files; a changed pair is used for new connections.
    pub tls_reload_secs: u64,
    /// With HTTPS: a plain-HTTP address that redirects every request to HTTPS.
    pub redirect_listen: Option<SocketAddr>,
}

impl Default for HttpSettings {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 3000)),
            request_timeout_secs: 60,
            shutdown_grace_secs: 30,
            trusted_proxies: Vec::new(),
            tls_cert_file: None,
            tls_key_file: None,
            tls_reload_secs: 300,
            redirect_listen: None,
        }
    }
}

impl HttpSettings {
    /// Whether the server speaks HTTPS itself.
    pub fn tls_enabled(&self) -> bool {
        self.tls_cert_file.is_some() && self.tls_key_file.is_some()
    }

    /// `(key, message)` of the first inconsistent TLS setting.
    pub fn validate_tls(&self) -> Result<(), (&'static str, String)> {
        match (&self.tls_cert_file, &self.tls_key_file) {
            (Some(_), None) => Err((
                "http.tls_key_file",
                "needed together with http.tls_cert_file".to_owned(),
            )),
            (None, Some(_)) => Err((
                "http.tls_cert_file",
                "needed together with http.tls_key_file".to_owned(),
            )),
            (None, None) if self.redirect_listen.is_some() => Err((
                "http.redirect_listen",
                "redirects to HTTPS, which is off: set http.tls_cert_file and http.tls_key_file".to_owned(),
            )),
            _ => Ok(()),
        }
    }
}

/// The database (E14.15, docs/dev/postgres.md). SQLite (`<data_dir>/ferabido-cove.db`) unless the binary was
/// built with the cargo feature `pg-store`; that build runs on PostgreSQL and needs `url` or `url_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct DatabaseSettings {
    /// `postgres://user:password@host/database` (PostgreSQL builds). Prefer `url_file`: the password is
    /// not in the process environment then.
    pub url: Option<String>,
    /// A file holding the URL (one line).
    pub url_file: Option<PathBuf>,
    /// The schema of the instance inside the database; created when missing. The connection's default
    /// schema (`public`) when absent.
    pub schema: Option<String>,
}

/// The metrics endpoint (E14.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsSettings {
    /// Serve Prometheus metrics at `/metrics`.
    pub enabled: bool,
    /// A file holding the bearer token (one line) a scraper sends. Without it only requests from the
    /// machine itself (loopback) are answered.
    pub token_file: Option<PathBuf>,
}

/// Defaults of the user interface (E08.11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiSettings {
    /// The form of German for everybody who chose none: `formal` (Sie) or `informal` (du), the name of a
    /// German catalogue form. Each user can choose their own in the appearance settings.
    pub german_address: String,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            german_address: "formal".to_owned(),
        }
    }
}

impl UiSettings {
    /// The instance default of the form of address, for the services.
    pub fn policy(&self) -> cove_core::text::UiPolicy {
        cove_core::text::UiPolicy {
            german_address: Some(self.german_address.clone()),
        }
    }

    fn validate(&self) -> Result<(), (&'static str, String)> {
        let forms = cove_core::mail::Language::DE.forms();
        if forms.contains(&self.german_address.as_str()) {
            Ok(())
        } else {
            Err((
                "ui.german_address",
                format!("`{}` is not one of: {}", self.german_address, forms.join(", ")),
            ))
        }
    }
}

/// The built-in SSH server (E06.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SshSettings {
    /// Serve SSH.
    pub enabled: bool,
    /// Address and port to listen on.
    pub listen: SocketAddr,
    /// The host name shown in SSH clone URLs. Empty: the host of the instance URL.
    pub advertised_host: String,
    /// The port shown in SSH clone URLs. 0: the port of `listen`. Set it when a port forwarding or a
    /// proxy serves SSH on another port (22).
    pub advertised_port: u16,
    /// Also generate and offer an RSA host key (for old clients without Ed25519).
    pub rsa_host_key: bool,
    /// Most connections open at once.
    pub max_connections: u64,
    /// Most connections open at once from one client address (IPv6: one /64 network).
    pub max_connections_per_address: u64,
    /// Seconds a client has to authenticate.
    pub auth_timeout_secs: u64,
    /// Seconds after which a connection without traffic is closed.
    pub idle_timeout_secs: u64,
    /// Authentication attempts allowed per connection.
    pub max_auth_attempts: u64,
}

impl Default for SshSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            listen: SocketAddr::from(([0, 0, 0, 0], 2222)),
            advertised_host: String::new(),
            advertised_port: 0,
            rsa_host_key: false,
            max_connections: 100,
            max_connections_per_address: 10,
            auth_timeout_secs: 30,
            idle_timeout_secs: 600,
            max_auth_attempts: 6,
        }
    }
}

/// Git serving (E06).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GitSettings {
    /// Most fetches that generate a pack at the same time; more wait. 0: the number of processors.
    pub max_concurrent_packs: u64,
    /// The most one push may send, in bytes (the repositories' `receive.maxInputSize`). 0: no limit.
    pub max_push_bytes: u64,
}

impl Default for GitSettings {
    fn default() -> Self {
        GitSettings {
            max_concurrent_packs: 0,
            max_push_bytes: cove_git::DEFAULT_MAX_PUSH_BYTES,
        }
    }
}

/// Periodic maintenance: the purges of ended sessions, deleted accounts, old audit entries, unused OAuth
/// clients and the repository trash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MaintenanceSettings {
    /// Seconds between two runs; the first run is one interval after the start. 0 switches it off.
    pub interval_secs: u64,
    /// Seconds between two runs of repository maintenance (garbage collection, commit-graph, sizes) over
    /// all repositories; the first run is one interval after the start. 0 switches it off.
    pub repository_interval_secs: u64,
}

impl Default for MaintenanceSettings {
    fn default() -> Self {
        Self {
            interval_secs: 3600,
            repository_interval_secs: 7 * 24 * 3600,
        }
    }
}

/// The cache of last commits per directory entry (E07.6, docs/dev/code-cache.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LastCommitSettings {
    /// The most the cache may hold, in bytes (an estimate of the rows' size). 0 switches the cache off.
    pub cache_bytes: u64,
    /// Milliseconds a request may walk the history for the last commits of a directory before it answers
    /// with what it has and leaves the rest to a job.
    pub quick_budget_ms: u64,
    /// Seconds the job that completes a partial answer may walk.
    pub job_budget_secs: u64,
}

impl Default for LastCommitSettings {
    fn default() -> Self {
        Self {
            cache_bytes: 256 * 1024 * 1024,
            quick_budget_ms: 150,
            job_budget_secs: 120,
        }
    }
}

impl LastCommitSettings {
    /// The settings as the services take them.
    pub fn policy(&self) -> cove_core::last_commits::LastCommitPolicy {
        cove_core::last_commits::LastCommitPolicy {
            cache_bytes: self.cache_bytes,
            quick_budget: std::time::Duration::from_millis(self.quick_budget_ms),
            job_budget: std::time::Duration::from_secs(self.job_budget_secs.max(1)),
        }
    }
}

/// Background jobs: the worker pool of the persistent queue (docs/dev/jobs.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobsSettings {
    /// Jobs that run at the same time. 0 starts no workers (jobs queue up and the scheduler runs).
    pub workers: u32,
    /// Seconds to wait for running jobs at shutdown before they are interrupted.
    pub shutdown_grace_secs: u64,
    /// Milliseconds between two looks of an idle worker (and of the scheduler) for due work.
    pub poll_interval_ms: u64,
    /// Seconds a worker holds a job before another may take it; running jobs renew it.
    pub lease_secs: u64,
    /// Seconds to wait after the first failed attempt; doubles with every further one.
    pub backoff_base_secs: u64,
    /// The longest wait between two attempts, in seconds.
    pub backoff_max_secs: u64,
    /// Days dead jobs are kept for inspection; 0 keeps them until deleted.
    pub dead_retention_days: u32,
}

impl Default for JobsSettings {
    fn default() -> Self {
        Self {
            workers: 4,
            shutdown_grace_secs: 30,
            poll_interval_ms: 1000,
            lease_secs: 300,
            backoff_base_secs: 10,
            backoff_max_secs: 3600,
            dead_retention_days: 30,
        }
    }
}

/// Mirrors and imports (E18; docs/dev/mirrors.md). The hosts they may reach follow `webhooks.allowed_hosts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MirrorSettings {
    /// The shortest interval, in seconds, a pull mirror or a push mirror may be set to.
    pub min_interval_secs: u64,
    /// The interval of a pull mirror made without one, in seconds.
    pub default_interval_secs: u64,
    /// How long an import or one synchronisation may take, in seconds.
    pub timeout_secs: u64,
}

impl Default for MirrorSettings {
    fn default() -> Self {
        Self {
            min_interval_secs: 600,
            default_interval_secs: 8 * 3600,
            timeout_secs: 3600,
        }
    }
}

impl MirrorSettings {
    /// The policy the services use.
    pub fn policy(&self) -> cove_core::mirrors::MirrorPolicy {
        let min = self.min_interval_secs.max(1);
        cove_core::mirrors::MirrorPolicy {
            min_interval: std::time::Duration::from_secs(min),
            default_interval: std::time::Duration::from_secs(self.default_interval_secs.max(min)),
            timeout: std::time::Duration::from_secs(self.timeout_secs.clamp(10, 24 * 3600)),
        }
    }
}

/// The back end of the object store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StorageBackend {
    /// A directory of the data directory.
    #[default]
    Local,
    /// An S3-compatible bucket.
    S3,
}

/// The object store (M47, E14.16; docs/dev/storage.md): attachments, package files, LFS objects and the
/// artifacts and caches of Actions, all content addressed.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageSettings {
    /// `local` or `s3`.
    pub backend: StorageBackend,
    /// The endpoint of the S3 server, `https://s3.eu-central-1.amazonaws.com` or `http://minio:9000`.
    pub s3_endpoint: String,
    /// The region of the signature.
    pub s3_region: String,
    /// The bucket (it must exist).
    pub s3_bucket: String,
    /// A prefix for every key, empty or ending in `/`.
    pub s3_prefix: String,
    /// The access key id.
    pub s3_access_key: String,
    /// The secret access key; better set through the environment or `s3_secret_key_file`.
    pub s3_secret_key: Option<String>,
    /// A file holding the secret access key (one line); wins over `s3_secret_key`.
    pub s3_secret_key_file: Option<PathBuf>,
    /// `endpoint/bucket/key` (true) or `bucket.endpoint/key` (false).
    pub s3_path_style: bool,
    /// Redirect LFS downloads to pre-signed bucket URLs instead of streaming them through this server.
    pub s3_presign_downloads: bool,
}

impl std::fmt::Debug for StorageSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageSettings")
            .field("backend", &self.backend)
            .field("s3_endpoint", &self.s3_endpoint)
            .field("s3_bucket", &self.s3_bucket)
            .field("s3_secret_key", &self.s3_secret_key.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

impl Default for StorageSettings {
    fn default() -> Self {
        Self {
            backend: StorageBackend::Local,
            s3_endpoint: String::new(),
            s3_region: "us-east-1".to_owned(),
            s3_bucket: String::new(),
            s3_prefix: String::new(),
            s3_access_key: String::new(),
            s3_secret_key: None,
            s3_secret_key_file: None,
            s3_path_style: true,
            s3_presign_downloads: false,
        }
    }
}

impl StorageSettings {
    /// The secret access key: the file wins over the setting. Never logged.
    fn secret_key(&self) -> Result<String, String> {
        if let Some(path) = &self.s3_secret_key_file {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("cannot read storage.s3_secret_key_file {}: {e}", path.display()))?;
            let line = text.lines().next().unwrap_or("").trim_end_matches('\r');
            if line.is_empty() {
                return Err(format!("storage.s3_secret_key_file {} is empty", path.display()));
            }
            return Ok(line.to_owned());
        }
        self.s3_secret_key
            .clone()
            .filter(|key| !key.is_empty())
            .ok_or_else(|| "storage.s3_secret_key (or storage.s3_secret_key_file) is not set".to_owned())
    }

    /// The S3 client configuration, or why it cannot be made.
    pub fn s3_config(&self) -> Result<cove_s3::S3Config, String> {
        for (key, value) in [
            ("storage.s3_endpoint", &self.s3_endpoint),
            ("storage.s3_bucket", &self.s3_bucket),
            ("storage.s3_access_key", &self.s3_access_key),
        ] {
            if value.is_empty() {
                return Err(format!("{key} is not set"));
            }
        }
        let mut config = cove_s3::S3Config::new(
            self.s3_endpoint.clone(),
            self.s3_region.clone(),
            self.s3_bucket.clone(),
            self.s3_access_key.clone(),
            self.secret_key()?,
        );
        config.prefix = self.s3_prefix.clone();
        config.path_style = self.s3_path_style;
        Ok(config)
    }

    /// The object store of the settings: `None` for the local directory (the default of the context).
    pub fn object_store(
        &self,
        staging: PathBuf,
    ) -> Result<Option<std::sync::Arc<dyn cove_core::attachments::ObjectStore>>, String> {
        match self.backend {
            StorageBackend::Local => Ok(None),
            StorageBackend::S3 => {
                let store = cove_s3::S3ObjectStore::new(self.s3_config()?, staging)
                    .map_err(|e| e.to_string())?
                    .with_presigned_downloads(self.s3_presign_downloads);
                Ok(Some(std::sync::Arc::new(store)))
            }
        }
    }
}

/// Git LFS (E19; docs/dev/lfs.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LfsSettings {
    /// Serve Git LFS (the batch API at `/{owner}/{repo}.git/info/lfs` and `git-lfs-authenticate`).
    pub enabled: bool,
    /// The largest LFS object in megabytes; 0: no limit.
    pub max_object_mb: u64,
    /// The most megabytes of LFS objects one repository may hold; 0: no limit.
    pub repository_quota_mb: u64,
    /// How long the bearer tokens of LFS actions live, in seconds.
    pub token_ttl_secs: u64,
    /// Put the content of LFS files into tar archives instead of their pointers.
    pub archive_include: bool,
}

impl Default for LfsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_object_mb: 0,
            repository_quota_mb: 0,
            token_ttl_secs: 900,
            archive_include: false,
        }
    }
}

impl LfsSettings {
    /// The policy the services use.
    pub fn policy(&self) -> cove_core::lfs::LfsPolicy {
        const MEGABYTE: u64 = 1024 * 1024;
        cove_core::lfs::LfsPolicy {
            enabled: self.enabled,
            max_object_bytes: self.max_object_mb.saturating_mul(MEGABYTE),
            repository_quota_bytes: self.repository_quota_mb.saturating_mul(MEGABYTE),
            token_ttl: std::time::Duration::from_secs(self.token_ttl_secs.clamp(30, 24 * 3600)),
            archive_include: self.archive_include,
        }
    }
}

/// Webhooks (E12.1; docs/dev/hooks.md): deliveries are background jobs with retries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebhookSettings {
    /// Host names and addresses a webhook may call although they are, or resolve to, a loopback, private,
    /// link-local or other non-public address. Everything else non-public is refused (SSRF protection).
    /// An entry is a host name (`ci.internal`), `*.suffix` for all names below a domain, or an IP address.
    pub allowed_hosts: Vec<String>,
    /// Seconds one delivery request may take.
    pub timeout_secs: u64,
    /// Attempts per delivery, the first included; the job backoff (`jobs.backoff_*`) lies between them.
    pub max_attempts: u32,
}

impl Default for WebhookSettings {
    fn default() -> Self {
        Self {
            allowed_hosts: Vec::new(),
            timeout_secs: 10,
            max_attempts: 5,
        }
    }
}

impl WebhookSettings {
    /// The policy the services use.
    pub fn policy(&self) -> cove_core::hooks::HookPolicy {
        cove_core::hooks::HookPolicy {
            timeout: std::time::Duration::from_secs(self.timeout_secs.clamp(1, 120)),
            max_attempts: self.max_attempts.clamp(1, 20),
        }
    }
}

/// Sign-in methods beyond the password (M39): authentication sources (E04.12, E04.15;
/// docs/dev/auth-sources.md) and reverse-proxy authentication (E04.14).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthSettings {
    /// Reverse-proxy authentication (E04.14).
    pub reverse_proxy: ReverseProxySettings,
    /// Refuse requests of the authentication sources (discovery, token exchange, userinfo, avatars) to
    /// loopback, private, link-local and other non-public addresses. Off by default: identity providers
    /// (Keycloak, Authentik, a company IdP) usually sit inside the network.
    pub block_internal_addresses: bool,
}

/// Outgoing e-mail (E13.3; docs/dev/mail.md): notification mails and account mails (address verification,
/// password reset). Mail is sent only by background jobs, with retries. There is no sendmail transport: the
/// server starts no child process.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MailSettings {
    /// Send e-mail. Off: nothing is queued, the pages for password reset and address verification are
    /// not offered.
    pub enabled: bool,
    /// Where messages go.
    pub transport: MailTransport,
    /// The SMTP server's host name.
    pub host: String,
    /// The SMTP port. 0: 587 for `starttls`, 465 for `tls`, 25 for `none`.
    pub port: u16,
    /// How the connection is secured.
    pub security: MailSecurity,
    /// The user name for `AUTH PLAIN` / `AUTH LOGIN`; unset: no login.
    pub user: Option<String>,
    /// The password. Better set through the environment (`COVE_MAIL_PASSWORD`) or `password_file`; it is
    /// never logged or shown.
    pub password: Option<String>,
    /// A file holding the password (one line); wins over `password`.
    pub password_file: Option<PathBuf>,
    /// The sender: `noreply@example.org` or `Forge <noreply@example.org>`.
    pub from: String,
    /// The name sent in `EHLO`; empty: this machine's host name.
    pub helo_name: String,
    /// Seconds to wait for connecting and for each answer of the server.
    pub timeout_secs: u64,
    /// Accept a server certificate that does not verify. Dangerous: removes the protection against
    /// a man in the middle.
    pub accept_invalid_certs: bool,
    /// The directory the `log` transport writes `.eml` files into; unset: the log only.
    pub log_dir: Option<PathBuf>,
    /// The maildir incoming mail is polled from (E13.8); none: replies by mail are off.
    pub incoming_maildir: Option<PathBuf>,
    /// The base address of incoming mail, `reply@example.org`; notification mails get
    /// `reply+r.<token>@example.org` as `Reply-To`.
    pub incoming_address: String,
    /// Delivery attempts of one message before the job is dead.
    pub max_attempts: u32,
    /// The language of mails to users who chose none: `en` or `de`.
    pub default_language: String,
}

impl std::fmt::Debug for MailSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MailSettings")
            .field("enabled", &self.enabled)
            .field("transport", &self.transport)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("password_file", &self.password_file)
            .field("from", &self.from)
            .finish_non_exhaustive()
    }
}

impl Default for MailSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            transport: MailTransport::Smtp,
            host: String::new(),
            port: 0,
            security: MailSecurity::StartTls,
            user: None,
            password: None,
            password_file: None,
            from: "ferabido-cove <noreply@localhost>".to_owned(),
            helo_name: String::new(),
            timeout_secs: 30,
            accept_invalid_certs: false,
            log_dir: None,
            incoming_maildir: None,
            incoming_address: String::new(),
            max_attempts: 8,
            default_language: "en".to_owned(),
        }
    }
}

/// Where mail goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MailTransport {
    /// An SMTP server.
    #[default]
    Smtp,
    /// The log (and files), for development.
    Log,
}

/// How the SMTP connection is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MailSecurity {
    /// `STARTTLS`, required (port 587).
    #[default]
    StartTls,
    /// TLS from the first byte (port 465).
    Tls,
    /// No encryption (a trusted local relay).
    None,
}

/// Rate limiting (E20.1; docs/concept/08-security.md). Limits are per client address (IPv6 by its /64),
/// per access token, and for sign-ins per account. Every limit is "N per minute on average, `burst` at
/// once".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RateLimitSettings {
    /// Switch rate limiting off (tests, or a proxy that does it).
    pub enabled: bool,
    /// The most keys (addresses, tokens) each limiter remembers; the stalest are dropped beyond it.
    pub max_keys: u32,
    /// Sign-in, sign-up, setup and consent pages, per address: requests per minute.
    pub auth_per_minute: u32,
    /// The same, requests at once.
    pub auth_burst: u32,
    /// OAuth token, revocation, registration and user info endpoints, per address.
    pub oauth_per_minute: u32,
    /// The same, requests at once.
    pub oauth_burst: u32,
    /// The MCP endpoint, per address.
    pub mcp_per_minute: u32,
    /// The same, requests at once.
    pub mcp_burst: u32,
    /// The REST API (`/api/`), per address.
    pub api_per_minute: u32,
    /// The same, requests at once.
    pub api_burst: u32,
    /// Git over HTTP, per address.
    pub git_per_minute: u32,
    /// The same, requests at once.
    pub git_burst: u32,
    /// Requests presenting a bearer token to MCP, API or git, per token.
    pub token_per_minute: u32,
    /// The same, requests at once.
    pub token_burst: u32,
    /// Failed sign-ins of one account before it is blocked with growing delays.
    pub sign_in_account_free_attempts: u32,
    /// Failed sign-ins from one address before it is blocked with growing delays.
    pub sign_in_address_free_attempts: u32,
    /// The block after the first failure beyond the free ones, in seconds; it doubles with each failure.
    pub sign_in_base_delay_secs: u64,
    /// The longest sign-in block, in seconds.
    pub sign_in_max_delay_secs: u64,
}

impl Default for RateLimitSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_keys: 10_000,
            auth_per_minute: 60,
            auth_burst: 20,
            oauth_per_minute: 120,
            oauth_burst: 40,
            mcp_per_minute: 1200,
            mcp_burst: 300,
            api_per_minute: 1200,
            api_burst: 300,
            git_per_minute: 1200,
            git_burst: 300,
            token_per_minute: 1200,
            token_burst: 300,
            sign_in_account_free_attempts: 5,
            sign_in_address_free_attempts: 20,
            sign_in_base_delay_secs: 2,
            sign_in_max_delay_secs: 15 * 60,
        }
    }
}

/// Reverse-proxy authentication (E04.14; docs/dev/reverse-proxy-auth.md): a trusted proxy that has
/// authenticated the person names them in a header. Web interface only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReverseProxySettings {
    /// Believe the user header of requests from the trusted proxies.
    pub enabled: bool,
    /// The header with the user name.
    pub user_header: String,
    /// The header with the e-mail address; empty: none is read.
    pub email_header: String,
    /// The header with the full name; empty: none is read.
    pub full_name_header: String,
    /// The proxies whose headers are believed, as addresses or CIDR ranges.
    pub trusted_proxies: Vec<String>,
    /// Create an account for an unknown user, under the registration policy.
    pub auto_create: bool,
}

impl Default for ReverseProxySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            user_header: "X-Forwarded-User".to_owned(),
            email_header: String::new(),
            full_name_header: String::new(),
            trusted_proxies: Vec::new(),
            auto_create: false,
        }
    }
}

impl ReverseProxySettings {
    /// Checks the settings; the error names the key and the problem. Nothing is checked while switched off.
    pub(crate) fn validate(&self) -> Result<(), (&'static str, String)> {
        if !self.enabled {
            return Ok(());
        }
        let header = |key: &'static str, value: &str, required: bool| {
            if value.is_empty() && !required {
                return Ok(());
            }
            http::HeaderName::from_bytes(value.as_bytes())
                .map(|_| ())
                .map_err(|_| (key, format!("`{value}` is not a header name")))
        };
        header("auth.reverse_proxy.user_header", &self.user_header, true)?;
        header("auth.reverse_proxy.email_header", &self.email_header, false)?;
        header(
            "auth.reverse_proxy.full_name_header",
            &self.full_name_header,
            false,
        )?;
        let key = "auth.reverse_proxy.trusted_proxies";
        if self.trusted_proxies.is_empty() {
            return Err((
                key,
                "is required while reverse-proxy authentication is enabled".to_owned(),
            ));
        }
        crate::proxy::TrustedProxies::parse(&self.trusted_proxies).map_err(|message| (key, message))?;
        Ok(())
    }
}

/// Security headers and the host for user content (E20.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecuritySettings {
    /// `max-age` of the `Strict-Transport-Security` header, in seconds, sent when `base_url` is
    /// `https://`. 0 turns the header off.
    pub hsts_max_age_secs: u64,
    /// Add `includeSubDomains` to the HSTS header.
    pub hsts_include_subdomains: bool,
    /// Add `preload` to the HSTS header (only when you submitted the domain to the preload list).
    pub hsts_preload: bool,
    /// A separate host name that serves user content (raw files, attachments) so scripts in it never run
    /// on the origin of the sign-in session, for example `usercontent.example.org`. Requests with this
    /// `Host` reach only the user content routes. Empty: user content is served from the main host
    /// (sandboxed).
    pub user_content_host: Option<String>,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            hsts_max_age_secs: 31_536_000,
            hsts_include_subdomains: false,
            hsts_preload: false,
            user_content_host: None,
        }
    }
}

/// Interfaces switched on. Each one is also off when its milestone has not yet added it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct InterfaceSettings {
    /// The MCP server at `/mcp`.
    pub mcp: bool,
    /// The web UI.
    pub web: bool,
    /// The REST API at `/api/v1`.
    pub api: bool,
    /// Git over HTTP: clone and fetch at `/{owner}/{repo}.git`.
    pub git: bool,
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        Self {
            mcp: true,
            web: true,
            api: true,
            git: true,
        }
    }
}

/// The MCP server at `/mcp` (docs/concept/03-mcp.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpSettings {
    /// Browser origins allowed besides the instance's own (`https://app.example.org`,
    /// `http://localhost:*`). Clients without an `Origin` header always pass.
    pub allowed_origins: Vec<String>,
    /// Largest request body in bytes.
    pub max_request_bytes: u64,
    /// Most sessions open at the same time.
    pub max_sessions: u64,
    /// Seconds after which a session without requests is closed.
    pub session_idle_secs: u64,
    /// Time limit of one tool call in seconds; it becomes the deadline of the services the tool calls.
    pub call_timeout_secs: u64,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            max_request_bytes: 4 * 1024 * 1024,
            max_sessions: 64,
            session_idle_secs: 30 * 60,
            call_timeout_secs: 30,
        }
    }
}

/// The first administrator, created at start when `admin_name` is set and the instance has no
/// administrator yet (for containers; elsewhere `ferabido-cove admin user create --admin`). Ignored, with a log
/// line, once an administrator exists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BootstrapSettings {
    /// The administrator's name.
    pub admin_name: Option<String>,
    /// The administrator's e-mail address.
    pub admin_email: Option<String>,
    /// A file holding the administrator's password (one line). Without it the administrator has no
    /// password and acts through the bootstrap token.
    pub admin_password_file: Option<PathBuf>,
    /// Where the bootstrap access token (scope `all`) is written, with mode 0600. Required with
    /// `admin_name`.
    pub token_file: Option<PathBuf>,
}

/// Description of one setting: the single table the loader, `config show` and the generated docs use.
#[derive(Debug, Clone, Copy)]
pub struct KeyInfo {
    /// Dotted TOML key, for example `http.listen`.
    pub key: &'static str,
    /// Long command line flag without the dashes, if the key has one.
    pub flag: Option<&'static str>,
    /// Human-readable type.
    pub ty: &'static str,
    /// What the setting does.
    pub description: &'static str,
}

impl KeyInfo {
    /// Environment variable of this key: `http.listen` becomes `COVE_HTTP_LISTEN`.
    pub fn env_name(&self) -> String {
        env_name(self.key)
    }
}

fn env_name(key: &str) -> String {
    format!("COVE_{}", key.to_ascii_uppercase().replace('.', "_"))
}

macro_rules! key {
    ($key:literal, $flag:expr, $ty:literal, $desc:literal) => {
        KeyInfo {
            key: $key,
            flag: $flag,
            ty: $ty,
            description: $desc,
        }
    };
}

/// Every setting, in the order of the structs. A test checks the table against the structs.
pub const KEYS: &[KeyInfo] = &[
    key!(
        "base_url",
        Some("base-url"),
        "string (URL)",
        "Public URL of the instance, used in links and clone URLs. Derived from the listen address when not set."
    ),
    key!(
        "data_dir",
        Some("data-dir"),
        "path",
        "Directory that holds everything the instance owns (database, repositories, keys, caches)."
    ),
    key!(
        "log.format",
        Some("log-format"),
        "`text` or `json`",
        "Log output format: human-readable lines or one JSON object per line."
    ),
    key!(
        "log.level",
        Some("log-level"),
        "string (tracing filter)",
        "Log filter in the syntax of `tracing_subscriber::EnvFilter`, for example `info` or `info,cove_store=debug`."
    ),
    key!(
        "http.listen",
        Some("listen"),
        "socket address",
        "Address and port the HTTP server listens on."
    ),
    key!(
        "http.request_timeout_secs",
        None,
        "integer (seconds)",
        "Longest time a request may take before it is answered with 503. Streaming git transfers set their own limits."
    ),
    key!(
        "http.shutdown_grace_secs",
        None,
        "integer (seconds)",
        "Longest time a shutdown waits for requests in flight before it closes them."
    ),
    key!(
        "http.trusted_proxies",
        None,
        "list of addresses or CIDR ranges (comma-separated in the environment)",
        "Reverse proxies whose `Forwarded` and `X-Forwarded-For` headers are believed, like `10.0.0.0/8` or `fd00::/8`. A request from any other peer is attributed to its socket address. Empty: no proxy is trusted."
    ),
    key!(
        "http.tls_cert_file",
        None,
        "path",
        "Built-in HTTPS: the certificate chain in PEM form, leaf first. Needs `http.tls_key_file`. Without both the server speaks plain HTTP (behind a reverse proxy that ends TLS, or on a trusted network). HTTP/2 is offered through ALPN."
    ),
    key!(
        "http.tls_key_file",
        None,
        "path",
        "Built-in HTTPS: the private key in PEM form (PKCS#8, PKCS#1 or SEC1). Needs `http.tls_cert_file`."
    ),
    key!(
        "http.tls_reload_secs",
        None,
        "integer (seconds)",
        "How often the certificate files are looked at; a changed pair (a renewed certificate) is used for new connections without a restart. A pair that does not load is logged and the old one stays in use."
    ),
    key!(
        "http.redirect_listen",
        None,
        "socket address",
        "With built-in HTTPS: a second address (for example `0.0.0.0:80`) that answers every plain-HTTP request with a redirect to HTTPS."
    ),
    key!(
        "interfaces.mcp",
        None,
        "boolean",
        "Serve the MCP server at `/mcp`. The local administrator session (`ferabido-cove mcp --local`) stays available."
    ),
    key!("interfaces.web", None, "boolean", "Serve the web UI."),
    key!(
        "interfaces.api",
        None,
        "boolean",
        "Serve the REST API at `/api/v1`."
    ),
    key!(
        "interfaces.git",
        None,
        "boolean",
        "Serve git over HTTP: clone and fetch at `/{owner}/{repo}.git`."
    ),
    key!(
        "auth.block_internal_addresses",
        None,
        "boolean",
        "Refuse requests of the authentication sources (OpenID Connect discovery, token exchange, userinfo, avatars) to loopback, private, link-local and other non-public addresses. Off by default, because identity providers are often inside the network; switch it on when only public providers are used."
    ),
    key!(
        "webhooks.allowed_hosts",
        None,
        "list of host names or addresses (comma-separated in the environment)",
        "Hosts a webhook may call although they are, or resolve to, a loopback, private, link-local or other non-public address. Without an entry here such targets are refused, so a hook cannot be used to reach the internal network. An entry is a host name (`ci.internal`), `*.suffix` for every name below a domain, or an IP address. Public targets need no entry."
    ),
    key!(
        "webhooks.timeout_secs",
        None,
        "integer (seconds)",
        "How long one webhook request may take, connecting and reading the answer included (1 to 120)."
    ),
    key!(
        "webhooks.max_attempts",
        None,
        "integer",
        "How often one webhook delivery is tried, the first attempt included, before it is marked failed (1 to 20). The wait between attempts follows `jobs.backoff_*`."
    ),
    key!(
        "mirrors.min_interval_secs",
        None,
        "integer (seconds)",
        "The shortest interval a pull mirror or a push mirror may have (at least 1). Mirrors reach hosts under the same rules as webhooks: `webhooks.allowed_hosts` lists the non-public hosts they may use."
    ),
    key!(
        "mirrors.default_interval_secs",
        None,
        "integer (seconds)",
        "The interval of a pull mirror that is made without one (8 hours)."
    ),
    key!(
        "mirrors.timeout_secs",
        None,
        "integer (seconds)",
        "How long an import by URL or one synchronisation of a mirror may take (10 to 86400). A transfer that is not finished by then is cancelled."
    ),
    key!(
        "lfs.enabled",
        None,
        "boolean",
        "Serve Git LFS: the batch API and the basic transfer at `/{owner}/{repo}.git/info/lfs`, the locks API and `git-lfs-authenticate` over SSH. Off: every LFS request is answered with 501."
    ),
    key!(
        "lfs.max_object_mb",
        None,
        "integer (megabytes)",
        "The largest LFS object accepted (0: no limit). A larger object is refused per object in the batch response (413)."
    ),
    key!(
        "lfs.repository_quota_mb",
        None,
        "integer (megabytes)",
        "The most LFS data one repository may hold (0: no limit). An object that does not fit is refused (413)."
    ),
    key!(
        "lfs.token_ttl_secs",
        None,
        "integer (seconds)",
        "How long the bearer tokens in the actions of a batch response and from `git-lfs-authenticate` stay valid (30 to 86400)."
    ),
    key!(
        "lfs.archive_include",
        None,
        "boolean",
        "Put the content of Git LFS files the repository holds into `.tar` and `.tar.gz` archives instead of their pointer files (as Gitea's option does). `.zip` archives always contain the pointers. Off by default: an archive then stays small and is the same for every viewer."
    ),
    key!(
        "storage.backend",
        None,
        "`local` or `s3`",
        "Where attachments, package files, LFS objects and the artifacts and caches of Actions are stored: `local` (a directory of the data directory, the default) or `s3` (an S3-compatible bucket). Move the data between them with `ferabido-cove storage migrate`."
    ),
    key!(
        "storage.s3_endpoint",
        None,
        "string (URL)",
        "The endpoint of the S3 server, for example `https://s3.eu-central-1.amazonaws.com` or `http://minio:9000`."
    ),
    key!(
        "storage.s3_region",
        None,
        "string",
        "The region the requests are signed for (`us-east-1` for most S3-compatible servers)."
    ),
    key!("storage.s3_bucket", None, "string", "The bucket. It must exist."),
    key!(
        "storage.s3_prefix",
        None,
        "string",
        "A prefix for every object key, empty or ending in `/`, so several instances can share a bucket."
    ),
    key!("storage.s3_access_key", None, "string", "The access key id."),
    key!(
        "storage.s3_secret_key",
        None,
        "string (secret)",
        "The secret access key. Prefer the environment variable or `storage.s3_secret_key_file` over the config file. It is never logged, and `config show` prints `***`."
    ),
    key!(
        "storage.s3_secret_key_file",
        None,
        "path",
        "A file holding the secret access key (one line); wins over `storage.s3_secret_key`."
    ),
    key!(
        "storage.s3_path_style",
        None,
        "boolean",
        "Address the bucket as `endpoint/bucket/key` (true, the default, what MinIO and most other servers want) or as `bucket.endpoint/key` (false, virtual-hosted style, for AWS)."
    ),
    key!(
        "storage.s3_presign_downloads",
        None,
        "boolean",
        "Answer LFS downloads (without a Range header) with a redirect to a pre-signed bucket URL that is valid for `lfs.token_ttl_secs`, instead of streaming the bytes through this server. The bucket must be reachable by the clients."
    ),
    key!(
        "mail.enabled",
        None,
        "boolean",
        "Send e-mail: notification mails, address verification and password reset. Off: nothing is queued and the pages for password reset and address verification are not offered."
    ),
    key!(
        "mail.transport",
        None,
        "`smtp` or `log`",
        "`smtp` delivers to an SMTP server (`mail.host`). `log` writes every message to the log (and to `mail.log_dir`) for development. There is no sendmail transport: the server starts no child process."
    ),
    key!(
        "mail.host",
        None,
        "string (host name)",
        "The SMTP server. The certificate of the server must be valid for this name."
    ),
    key!(
        "mail.port",
        None,
        "integer",
        "The SMTP port. 0: 587 for `starttls`, 465 for `tls`, 25 for `none`."
    ),
    key!(
        "mail.security",
        None,
        "`starttls`, `tls` or `none`",
        "`starttls` upgrades the connection and refuses a server that does not offer it; `tls` encrypts from the first byte; `none` sends in clear (a trusted local relay only)."
    ),
    key!(
        "mail.user",
        None,
        "string",
        "The user name for `AUTH PLAIN` / `AUTH LOGIN`. Unset: no login."
    ),
    key!(
        "mail.password",
        None,
        "string (secret)",
        "The password of `mail.user`. Prefer the environment variable or `mail.password_file` over the config file. It is never logged, and `config show` prints `***`."
    ),
    key!(
        "mail.password_file",
        None,
        "path",
        "A file holding the password of `mail.user` (one line); wins over `mail.password`."
    ),
    key!(
        "mail.from",
        None,
        "string (address)",
        "The sender of every message: `noreply@example.org` or `Forge <noreply@example.org>`."
    ),
    key!(
        "mail.helo_name",
        None,
        "string (host name)",
        "The name sent in `EHLO`. Empty: this machine's host name."
    ),
    key!(
        "mail.timeout_secs",
        None,
        "integer (seconds)",
        "How long to wait for connecting and for each answer of the SMTP server before the attempt fails (and is retried later)."
    ),
    key!(
        "mail.accept_invalid_certs",
        None,
        "boolean",
        "Accept a server certificate that does not verify (self-signed, wrong name). Dangerous: it removes the protection TLS gives against a man in the middle."
    ),
    key!(
        "mail.log_dir",
        None,
        "path",
        "With `mail.transport = log`: also write every message as an `.eml` file into this directory."
    ),
    key!(
        "mail.incoming_maildir",
        None,
        "path",
        "A maildir (with `new/` and `cur/`) that incoming mail is delivered into by your MTA or a fetcher (getmail, fetchmail, mbsync). The job `mail.poll` reads it every minute: a reply to a notification mail becomes a comment, a reply starting with `unsubscribe` mutes the thread. Needs `mail.incoming_address`. Empty: replies by mail are off."
    ),
    key!(
        "mail.incoming_address",
        None,
        "address",
        "The mailbox the maildir belongs to, for example `reply@example.org`. Notification mails get the `Reply-To` `reply+r.<signed token>@example.org`, so the MTA must deliver `reply+*@example.org` into `mail.incoming_maildir`. Empty: replies by mail are off."
    ),
    key!(
        "mail.max_attempts",
        None,
        "integer",
        "How often delivery of one message is tried (with `jobs.backoff_*` between the attempts) before the job is dead; administrators see dead jobs with `list_jobs`."
    ),
    key!(
        "mail.default_language",
        None,
        "`en` or `de`",
        "The language of mails to users who have chosen none."
    ),
    key!(
        "ui.german_address",
        None,
        "`formal` or `informal`",
        "The form of address in German texts (pages, messages, e-mails) for everybody who chose none: `formal` (Sie) or `informal` (du). Each user can choose their own in the appearance settings. Other languages are not affected."
    ),
    key!(
        "git.max_concurrent_packs",
        None,
        "integer",
        "Most fetches that generate a pack at the same time. Further fetches wait up to a minute for a free slot, then get 503 with `Retry-After`. 0: the number of processors."
    ),
    key!(
        "git.max_push_bytes",
        None,
        "integer",
        "The most one push may send, in bytes. A larger push is refused with a message to the client (`receive.maxInputSize`); read when a repository is opened, so a change applies after a restart. 0: no limit."
    ),
    key!(
        "ssh.enabled",
        None,
        "boolean",
        "Serve the built-in SSH server (public key authentication only; git over SSH). Host keys are generated in `<data_dir>/ssh` on the first start."
    ),
    key!(
        "ssh.listen",
        None,
        "socket address",
        "Address and port the SSH server listens on."
    ),
    key!(
        "ssh.advertised_host",
        None,
        "host name",
        "The host name shown in SSH clone URLs. Empty (the default): the host of the instance's URL. Only for display; the server listens where `ssh.listen` says."
    ),
    key!(
        "ssh.advertised_port",
        None,
        "integer (port)",
        "The port shown in SSH clone URLs. 0 (the default): the port of `ssh.listen`. On 22 the URLs are the short `git@host:owner/repo.git`; set it when a port forwarding or `CAP_NET_BIND_SERVICE` makes SSH reachable on 22 (see `docs/dev/git.md`)."
    ),
    key!(
        "ssh.rsa_host_key",
        None,
        "boolean",
        "Also generate and offer an RSA host key, for old clients without Ed25519. Ed25519 is always offered."
    ),
    key!(
        "ssh.max_connections",
        None,
        "integer",
        "Most SSH connections open at the same time; further ones are closed at once."
    ),
    key!(
        "ssh.max_connections_per_address",
        None,
        "integer",
        "Most SSH connections open at the same time from one client address (IPv6: one /64 network)."
    ),
    key!(
        "ssh.auth_timeout_secs",
        None,
        "integer (seconds)",
        "Time a client has from connecting to a finished authentication before the connection is closed."
    ),
    key!(
        "ssh.idle_timeout_secs",
        None,
        "integer (seconds)",
        "Time after which an SSH connection without traffic is closed."
    ),
    key!(
        "ssh.max_auth_attempts",
        None,
        "integer",
        "Authentication attempts one SSH connection may make before it is closed."
    ),
    key!(
        "mcp.allowed_origins",
        None,
        "list of origins (comma-separated in the environment)",
        "Browser origins allowed to call `/mcp` besides the instance's own, like `https://app.example.org` or `http://localhost:*`. Requests without an `Origin` header (every non-browser client) always pass; other origins get 403."
    ),
    key!(
        "mcp.max_request_bytes",
        None,
        "integer (bytes)",
        "Largest request body the MCP endpoint accepts (413 above it)."
    ),
    key!(
        "mcp.max_sessions",
        None,
        "integer",
        "Most MCP sessions open at the same time; a new session beyond it is answered with 503."
    ),
    key!(
        "mcp.session_idle_secs",
        None,
        "integer (seconds)",
        "An MCP session without requests for this long is closed."
    ),
    key!(
        "mcp.call_timeout_secs",
        None,
        "integer (seconds)",
        "Time limit of one MCP tool call. It becomes the deadline of the services and library calls the tool makes; a call over it is stopped and answered with `deadline_exceeded`."
    ),
    key!(
        "maintenance.interval_secs",
        None,
        "integer (seconds)",
        "Seconds between runs of the periodic purges: ended sessions, accounts whose deletion grace period is over, tool calls and security log entries past `audit_retention_days`, unused dynamically registered OAuth clients, the repository trash. The first run is one interval after the start. 0 switches the purges off."
    ),
    key!(
        "maintenance.repository_interval_secs",
        None,
        "integer (seconds)",
        "Seconds between runs of repository maintenance over all repositories: garbage collection, the commit-graph and the measurement of the sizes, one repository after the other, never blocking pushes. The first run is one interval after the start (default one week). 0 switches it off. `ferabido-cove maintain` and the MCP tool `run_repository_maintenance` run it by hand."
    ),
    key!(
        "last_commits.cache_bytes",
        None,
        "integer (bytes)",
        "The most the cache of last commits per directory entry may hold (an estimate of the stored rows' size). Above it the least recently used maps are deleted. 0 switches the cache and its jobs off: every directory listing then walks the history within `last_commits.quick_budget_ms`."
    ),
    key!(
        "last_commits.quick_budget_ms",
        None,
        "integer (milliseconds)",
        "How long a request may walk the history to find the last commit of every entry of a directory. When that is not enough the request answers with the entries found so far and a job finishes the rest."
    ),
    key!(
        "last_commits.job_budget_secs",
        None,
        "integer (seconds)",
        "How long the job that completes a partial directory answer may walk the history. A walk that is not finished by then fails the job (visible to administrators with `list_jobs`)."
    ),
    key!(
        "jobs.workers",
        None,
        "integer",
        "Background jobs (mail, webhooks and other deferred work) that run at the same time. 0 starts no workers: jobs queue up and nothing runs them."
    ),
    key!(
        "jobs.shutdown_grace_secs",
        None,
        "integer (seconds)",
        "At shutdown the workers stop taking jobs and the server waits this long for running jobs. Jobs still running then are interrupted and run again at the next start."
    ),
    key!(
        "jobs.poll_interval_ms",
        None,
        "integer (milliseconds)",
        "How often an idle worker, and the scheduler of periodic tasks, looks for due work. A cheap read; a new job waits this long at most."
    ),
    key!(
        "jobs.lease_secs",
        None,
        "integer (seconds)",
        "How long a worker holds a job before another worker may take it over (a crashed or hung worker). Running jobs renew the lease every third of it."
    ),
    key!(
        "jobs.backoff_base_secs",
        None,
        "integer (seconds)",
        "The wait before the second attempt of a failed job; it doubles with every further failure, with a random spread of 20 percent."
    ),
    key!(
        "jobs.backoff_max_secs",
        None,
        "integer (seconds)",
        "The longest wait between two attempts of a failed job."
    ),
    key!(
        "jobs.dead_retention_days",
        None,
        "integer (days)",
        "Dead jobs (failed for good) are kept this long for inspection with `list_jobs`, then deleted. 0 keeps them until an administrator deletes them."
    ),
    key!(
        "rate_limit.enabled",
        None,
        "boolean",
        "Rate limiting of the HTTP endpoints. Turn it off only when a proxy in front does it."
    ),
    key!(
        "rate_limit.max_keys",
        None,
        "integer",
        "The most addresses or tokens each limiter remembers; beyond it the stalest are forgotten, so memory stays bounded."
    ),
    key!(
        "rate_limit.auth_per_minute",
        None,
        "integer (requests per minute)",
        "Average requests per minute one client address (IPv6: one /64 network) may make to sign-in, sign-up, setup and consent pages. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers."
    ),
    key!(
        "rate_limit.auth_burst",
        None,
        "integer (requests)",
        "Requests one client address may make at once to sign-in, sign-up, setup and consent pages before the per-minute rate applies."
    ),
    key!(
        "rate_limit.oauth_per_minute",
        None,
        "integer (requests per minute)",
        "Average requests per minute one client address (IPv6: one /64 network) may make to OAuth token, revocation, registration and user info endpoints. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers."
    ),
    key!(
        "rate_limit.oauth_burst",
        None,
        "integer (requests)",
        "Requests one client address may make at once to OAuth token, revocation, registration and user info endpoints before the per-minute rate applies."
    ),
    key!(
        "rate_limit.mcp_per_minute",
        None,
        "integer (requests per minute)",
        "Average requests per minute one client address (IPv6: one /64 network) may make to the MCP endpoint. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers."
    ),
    key!(
        "rate_limit.mcp_burst",
        None,
        "integer (requests)",
        "Requests one client address may make at once to the MCP endpoint before the per-minute rate applies."
    ),
    key!(
        "rate_limit.api_per_minute",
        None,
        "integer (requests per minute)",
        "Average requests per minute one client address (IPv6: one /64 network) may make to the REST API under `/api/`. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers."
    ),
    key!(
        "rate_limit.api_burst",
        None,
        "integer (requests)",
        "Requests one client address may make at once to the REST API under `/api/` before the per-minute rate applies."
    ),
    key!(
        "rate_limit.git_per_minute",
        None,
        "integer (requests per minute)",
        "Average requests per minute one client address (IPv6: one /64 network) may make to git over HTTP. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers."
    ),
    key!(
        "rate_limit.git_burst",
        None,
        "integer (requests)",
        "Requests one client address may make at once to git over HTTP before the per-minute rate applies."
    ),
    key!(
        "rate_limit.token_per_minute",
        None,
        "integer (requests per minute)",
        "Average requests per minute one access token may make to MCP, the API or git, whatever address they come from."
    ),
    key!(
        "rate_limit.token_burst",
        None,
        "integer (requests)",
        "Requests one access token may make at once."
    ),
    key!(
        "rate_limit.sign_in_account_free_attempts",
        None,
        "integer",
        "Failed sign-ins of one account (whether or not it exists) that cost nothing; each further failure blocks the account for twice as long as the one before."
    ),
    key!(
        "rate_limit.sign_in_address_free_attempts",
        None,
        "integer",
        "The same per client address (IPv6: per /64 network)."
    ),
    key!(
        "rate_limit.sign_in_base_delay_secs",
        None,
        "integer (seconds)",
        "The block after the first failure beyond the free ones. It doubles with every further failure."
    ),
    key!(
        "rate_limit.sign_in_max_delay_secs",
        None,
        "integer (seconds)",
        "The longest sign-in block."
    ),
    key!(
        "security.hsts_max_age_secs",
        None,
        "integer (seconds)",
        "`max-age` of the `Strict-Transport-Security` header. It is sent only when `base_url` is `https://`. 0 turns it off."
    ),
    key!(
        "security.hsts_include_subdomains",
        None,
        "boolean",
        "Add `includeSubDomains` to the HSTS header."
    ),
    key!(
        "security.hsts_preload",
        None,
        "boolean",
        "Add `preload` to the HSTS header. Set it only when the domain is on the browsers' preload list."
    ),
    key!(
        "security.user_content_host",
        None,
        "string (host name)",
        "A separate host name for user content (raw files, attachments), like `usercontent.example.org`; point it at the same server. Requests with this `Host` reach only the user content routes and carry no session cookie. Unset: user content is served from the main host with `Content-Security-Policy: sandbox`."
    ),
    key!(
        "auth.reverse_proxy.enabled",
        None,
        "boolean",
        "Sign in the web interface the user a trusted reverse proxy names in a header (needs `auth.reverse_proxy.trusted_proxies`). The proxy must remove that header from client requests. Git over HTTP, SSH and MCP are not affected."
    ),
    key!(
        "auth.reverse_proxy.user_header",
        None,
        "string (header name)",
        "The header with the user name of a request from a trusted proxy."
    ),
    key!(
        "auth.reverse_proxy.email_header",
        None,
        "string (header name)",
        "The header with the e-mail address, used when an account is created. Empty: none is read; a made-up address on `reverse-proxy.invalid` is used."
    ),
    key!(
        "auth.reverse_proxy.full_name_header",
        None,
        "string (header name)",
        "The header with the full name, used when an account is created. Empty: none is read."
    ),
    key!(
        "auth.reverse_proxy.trusted_proxies",
        None,
        "list of addresses or CIDR ranges (comma-separated in the environment)",
        "The proxies whose user header is believed, like `127.0.0.1`, `10.0.0.0/8` or `fd00::/8`; compared with the socket address of the connection, never with a forwarded one. Required when the method is enabled."
    ),
    key!(
        "auth.reverse_proxy.auto_create",
        None,
        "boolean",
        "Create an account for a user the proxy names who has none. The registration policy and the e-mail domain allow-list apply: `closed` creates nothing, `open` an active account, `approval` a disabled one that waits for an administrator."
    ),
    key!(
        "bootstrap.admin_name",
        None,
        "string",
        "Name of the first administrator, created at start when the instance has none (for containers). Ignored once an administrator exists."
    ),
    key!(
        "bootstrap.admin_email",
        None,
        "string",
        "E-mail address of the first administrator."
    ),
    key!(
        "bootstrap.admin_password_file",
        None,
        "path",
        "File holding the first administrator's password (one line). Without it the administrator has no password and acts through the bootstrap token."
    ),
    key!(
        "bootstrap.token_file",
        None,
        "path",
        "Where the bootstrap access token (scope `all`) is written, with mode 0600. Required with `bootstrap.admin_name`."
    ),
    key!(
        "database.url",
        None,
        "string",
        "PostgreSQL builds only (cargo feature `pg-store`): the connection URL `postgres://user:password@host/database`. SQLite builds refuse a value. Prefer `database.url_file`."
    ),
    key!(
        "database.url_file",
        None,
        "path",
        "PostgreSQL builds only: a file holding the connection URL (one line)."
    ),
    key!(
        "database.schema",
        None,
        "string",
        "PostgreSQL builds only: the schema of the instance inside the database (created when missing). Default: the connection's default schema."
    ),
    key!(
        "metrics.enabled",
        None,
        "boolean",
        "Serve Prometheus metrics at `/metrics`: requests, git calls, database queries, background jobs, tool calls, sizes. Off by default."
    ),
    key!(
        "metrics.token_file",
        None,
        "path",
        "A file holding the bearer token (one line) a scraper sends as `Authorization: Bearer <token>`. Without it `/metrics` answers requests from the machine itself (loopback) only."
    ),
];

/// Environment variables with these prefixes (and `COVE_CONFIG` itself) are not settings.
const IGNORED_ENV_PREFIXES: &[&str] = &["COVE_TEST_", "COVE_BUILD_", "COVE_DEV_"];
/// Environment variable naming the config file.
pub const CONFIG_ENV: &str = "COVE_CONFIG";

/// Where an effective value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Built-in default.
    Default,
    /// The config file at this path.
    File(PathBuf),
    /// This environment variable.
    Env(String),
    /// This command line flag (with the dashes).
    Flag(String),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::File(p) => write!(f, "file {}", p.display()),
            Self::Env(n) => write!(f, "env {n}"),
            Self::Flag(n) => write!(f, "flag {n}"),
        }
    }
}

/// Values given on the command line. Strings are parsed like the same value in the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flags {
    /// `--data-dir`
    pub data_dir: Option<String>,
    /// `--listen`
    pub listen: Option<String>,
    /// `--base-url`
    pub base_url: Option<String>,
    /// `--log-format`
    pub log_format: Option<String>,
    /// `--log-level`
    pub log_level: Option<String>,
}

/// Everything the loader looks at. Only `main` reads the process environment and fills this in.
#[derive(Debug, Clone)]
pub struct LoadInput {
    /// `--config`; when set, the file must exist. `COVE_CONFIG` in `env` has the same effect (the flag wins).
    pub config_file: Option<PathBuf>,
    /// File read when no file is named and it exists. Default `./config.toml`.
    pub default_config_file: PathBuf,
    /// Environment as name/value pairs; only `COVE_*` entries matter.
    pub env: Vec<(String, String)>,
    /// Command line flags.
    pub flags: Flags,
}

impl Default for LoadInput {
    fn default() -> Self {
        Self {
            config_file: None,
            default_config_file: PathBuf::from("config.toml"),
            env: Vec::new(),
            flags: Flags::default(),
        }
    }
}

/// Source of every key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sources(BTreeMap<&'static str, Source>);

impl Sources {
    /// Source of `key` (a dotted key from [`KEYS`]).
    pub fn get(&self, key: &str) -> Option<&Source> {
        self.0.get(key)
    }
}

/// Result of loading: the settings and where each value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// Effective settings.
    pub settings: Settings,
    /// Source of every key.
    pub sources: Sources,
    /// The config file that was read, if any.
    pub config_file: Option<PathBuf>,
}

/// Errors while loading settings.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A key in the config file that does not exist.
    #[error("unknown key `{key}` in {}{}", .path.display(), did_you_mean(.suggestion))]
    UnknownFileKey {
        /// The offending key.
        key: String,
        /// The file.
        path: PathBuf,
        /// Closest known key.
        suggestion: Option<String>,
    },
    /// An environment variable `COVE_*` that is no setting.
    #[error("unknown environment variable `{name}`{}", did_you_mean(.suggestion))]
    UnknownEnv {
        /// The variable.
        name: String,
        /// Closest known variable.
        suggestion: Option<String>,
    },
    /// A value that cannot be used for its key.
    #[error("invalid value for `{key}` from {origin}: {message}")]
    InvalidValue {
        /// The key.
        key: String,
        /// Where the value came from.
        origin: Source,
        /// What is wrong.
        message: String,
    },
    /// The explicitly named config file does not exist.
    #[error("config file {} does not exist", .0.display())]
    MissingFile(PathBuf),
    /// The config file could not be read.
    #[error("cannot read config file {}: {source}", .path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Cause.
        source: std::io::Error,
    },
    /// The config file is not valid TOML.
    #[error("cannot parse config file {}: {message}", .path.display())]
    Parse {
        /// The file.
        path: PathBuf,
        /// Cause.
        message: String,
    },
}

fn did_you_mean(s: &Option<String>) -> String {
    s.as_ref()
        .map(|s| format!("; did you mean `{s}`?"))
        .unwrap_or_default()
}

/// Closest candidate by edit distance, if it is close enough to be a likely typo.
fn closest<'a>(input: &str, candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    candidates
        .map(|c| (strsim::levenshtein(input, c), c))
        .min_by_key(|(d, _)| *d)
        .filter(|(d, _)| *d <= (input.len() / 3).max(2))
        .map(|(_, c)| c.to_owned())
}

type Table = toml::map::Map<String, toml::Value>;

/// A settings value with every optional key present, to derive the shape of all keys.
fn sample_table() -> Table {
    let s = Settings {
        base_url: Some(String::new()),
        security: SecuritySettings {
            user_content_host: Some(String::new()),
            ..SecuritySettings::default()
        },
        mail: MailSettings {
            user: Some(String::new()),
            password: Some(String::new()),
            password_file: Some(PathBuf::new()),
            log_dir: Some(PathBuf::new()),
            incoming_maildir: Some(PathBuf::new()),
            ..MailSettings::default()
        },
        storage: StorageSettings {
            s3_secret_key: Some(String::new()),
            s3_secret_key_file: Some(PathBuf::new()),
            ..StorageSettings::default()
        },
        http: HttpSettings {
            tls_cert_file: Some(PathBuf::new()),
            tls_key_file: Some(PathBuf::new()),
            redirect_listen: Some(SocketAddr::from(([0, 0, 0, 0], 80))),
            ..HttpSettings::default()
        },
        metrics: MetricsSettings {
            token_file: Some(PathBuf::new()),
            ..MetricsSettings::default()
        },
        database: DatabaseSettings {
            url: Some(String::new()),
            url_file: Some(PathBuf::new()),
            schema: Some(String::new()),
        },
        bootstrap: BootstrapSettings {
            admin_name: Some(String::new()),
            admin_email: Some(String::new()),
            admin_password_file: Some(PathBuf::new()),
            token_file: Some(PathBuf::new()),
        },
        ..Settings::default()
    };
    match toml::Value::try_from(&s) {
        Ok(toml::Value::Table(t)) => t,
        _ => Table::new(),
    }
}

fn flatten(prefix: &str, table: &Table, out: &mut Vec<(String, toml::Value)>) {
    for (k, v) in table {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            toml::Value::Table(t) => flatten(&key, t, out),
            other => out.push((key, other.clone())),
        }
    }
}

fn set_path(table: &mut Table, key: &str, value: toml::Value) {
    match key.split_once('.') {
        None => {
            table.insert(key.to_owned(), value);
        }
        Some((head, rest)) => {
            let entry = table
                .entry(head.to_owned())
                .or_insert_with(|| toml::Value::Table(Table::new()));
            if let toml::Value::Table(t) = entry {
                set_path(t, rest, value);
            }
        }
    }
}

struct Builder {
    table: Table,
    sources: BTreeMap<&'static str, Source>,
}

impl Builder {
    fn set(&mut self, info: &'static KeyInfo, value: toml::Value, source: Source) -> Result<(), ConfigError> {
        let old = self.table.clone();
        set_path(&mut self.table, info.key, value);
        if let Err(e) = toml::Value::Table(self.table.clone()).try_into::<Settings>() {
            self.table = old;
            return Err(ConfigError::InvalidValue {
                key: info.key.to_owned(),
                origin: source,
                message: e.message().to_owned(),
            });
        }
        self.sources.insert(info.key, source);
        Ok(())
    }

    /// Set from text (environment or flag), typed after the default of the key.
    fn set_text(&mut self, info: &'static KeyInfo, text: &str, source: Source) -> Result<(), ConfigError> {
        let sample = sample_table();
        let mut flat = Vec::new();
        flatten("", &sample, &mut flat);
        let value =
            match flat.iter().find(|(k, _)| k == info.key).map(|(_, v)| v) {
                Some(toml::Value::Boolean(_)) => text
                    .trim()
                    .parse::<bool>()
                    .map(toml::Value::Boolean)
                    .map_err(|_| ConfigError::InvalidValue {
                        key: info.key.to_owned(),
                        origin: source.clone(),
                        message: format!("`{text}` is not a boolean (use true or false)"),
                    })?,
                Some(toml::Value::Integer(_)) => text
                    .trim()
                    .parse::<i64>()
                    .map(toml::Value::Integer)
                    .map_err(|_| ConfigError::InvalidValue {
                        key: info.key.to_owned(),
                        origin: source.clone(),
                        message: format!("`{text}` is not an integer"),
                    })?,
                Some(toml::Value::Array(_)) => toml::Value::Array(
                    text.split(',')
                        .map(str::trim)
                        .filter(|item| !item.is_empty())
                        .map(|item| toml::Value::String(item.to_owned()))
                        .collect(),
                ),
                _ => toml::Value::String(text.to_owned()),
            };
        self.set(info, value, source)
    }
}

fn find_key(key: &str) -> Option<&'static KeyInfo> {
    KEYS.iter().find(|k| k.key == key)
}

impl Settings {
    /// Merge defaults, config file, environment and flags (later wins) and record the sources.
    pub fn load(input: &LoadInput) -> Result<Loaded, ConfigError> {
        let mut b = Builder {
            table: match toml::Value::try_from(Settings::default()) {
                Ok(toml::Value::Table(t)) => t,
                _ => Table::new(),
            },
            sources: KEYS.iter().map(|k| (k.key, Source::Default)).collect(),
        };

        // Which file?
        let env_config = input
            .env
            .iter()
            .find(|(n, v)| n == CONFIG_ENV && !v.is_empty())
            .map(|(_, v)| PathBuf::from(v));
        let explicit = input.config_file.clone().or(env_config);
        let (path, required) = match explicit {
            Some(p) => (p, true),
            None => (input.default_config_file.clone(), false),
        };
        let mut used_file = None;
        if path.is_file() {
            Self::apply_file(&mut b, &path)?;
            used_file = Some(path);
        } else if required {
            return Err(ConfigError::MissingFile(path));
        }

        // Environment.
        let mut env: Vec<&(String, String)> = input
            .env
            .iter()
            .filter(|(n, _)| {
                n.starts_with("COVE_")
                    && n != CONFIG_ENV
                    && !IGNORED_ENV_PREFIXES.iter().any(|p| n.starts_with(p))
            })
            .collect();
        env.sort();
        for (name, value) in env {
            let Some(info) = KEYS.iter().find(|k| &k.env_name() == name) else {
                let names: Vec<String> = KEYS.iter().map(KeyInfo::env_name).collect();
                return Err(ConfigError::UnknownEnv {
                    name: name.clone(),
                    suggestion: closest(name, names.iter().map(String::as_str)),
                });
            };
            b.set_text(info, value, Source::Env(name.clone()))?;
        }

        // Flags.
        let f = &input.flags;
        let flags = [
            ("data_dir", &f.data_dir),
            ("http.listen", &f.listen),
            ("base_url", &f.base_url),
            ("log.format", &f.log_format),
            ("log.level", &f.log_level),
        ];
        for (key, value) in flags {
            if let (Some(value), Some(info)) = (value, find_key(key)) {
                let flag = info.flag.unwrap_or(key);
                b.set_text(info, value, Source::Flag(format!("--{flag}")))?;
            }
        }

        let settings =
            toml::Value::Table(b.table)
                .try_into::<Settings>()
                .map_err(|e| ConfigError::InvalidValue {
                    key: String::new(),
                    origin: Source::Default,
                    message: e.message().to_owned(),
                })?;
        if let Err(message) = crate::proxy::TrustedProxies::parse(&settings.http.trusted_proxies) {
            return Err(ConfigError::InvalidValue {
                key: "http.trusted_proxies".to_owned(),
                origin: b
                    .sources
                    .get("http.trusted_proxies")
                    .cloned()
                    .unwrap_or(Source::Default),
                message,
            });
        }
        if let Err((key, message)) = settings.http.validate_tls() {
            return Err(ConfigError::InvalidValue {
                origin: b.sources.get(key).cloned().unwrap_or(Source::Default),
                key: key.to_owned(),
                message,
            });
        }
        if let Err((key, message)) = settings.auth.reverse_proxy.validate() {
            return Err(ConfigError::InvalidValue {
                origin: b.sources.get(key).cloned().unwrap_or(Source::Default),
                key: key.to_owned(),
                message,
            });
        }
        if let Err((key, message)) = settings.ui.validate() {
            return Err(ConfigError::InvalidValue {
                origin: b.sources.get(key).cloned().unwrap_or(Source::Default),
                key: key.to_owned(),
                message,
            });
        }
        Ok(Loaded {
            settings,
            sources: Sources(b.sources),
            config_file: used_file,
        })
    }

    fn apply_file(b: &mut Builder, path: &Path) -> Result<(), ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        let table: Table = toml::from_str(&text).map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.message().to_owned(),
        })?;
        let mut flat = Vec::new();
        flatten("", &table, &mut flat);
        for (key, value) in flat {
            let Some(info) = find_key(&key) else {
                return Err(ConfigError::UnknownFileKey {
                    suggestion: closest(&key, KEYS.iter().map(|k| k.key)),
                    key,
                    path: path.to_owned(),
                });
            };
            b.set(info, value, Source::File(path.to_owned()))?;
        }
        Ok(())
    }
}

impl Loaded {
    /// Effective values as `key = value` with their source, one line per key, for `config show`.
    pub fn show(&self) -> String {
        let mut flat = Vec::new();
        if let Ok(toml::Value::Table(t)) = toml::Value::try_from(&self.settings) {
            flatten("", &t, &mut flat);
        }
        let width = KEYS.iter().map(|k| k.key.len()).max().unwrap_or(0);
        let mut out = String::new();
        for info in KEYS {
            let value = flat
                .iter()
                .find(|(k, _)| k == info.key)
                .map_or_else(|| "(unset)".to_owned(), |(_, v)| v.to_string());
            // A secret is never printed.
            let value = if (info.key == "mail.password" || info.key == "storage.s3_secret_key")
                && value != "(unset)"
            {
                "\"***\"".to_owned()
            } else {
                value
            };
            let source = self.sources.get(info.key).cloned().unwrap_or(Source::Default);
            out.push_str(&format!("{:<width$} = {value}  ({source})\n", info.key));
        }
        out
    }
}

/// The settings as the administration pages show them (E14.12): every key with its value and source. A
/// secret is shown as `***`. Without `sources` a value that differs from the default counts as set by
/// `configuration`.
pub fn fixed_settings(
    settings: &Settings,
    sources: Option<&Sources>,
) -> Vec<cove_core::system::FixedSetting> {
    let mut flat = Vec::new();
    if let Ok(toml::Value::Table(t)) = toml::Value::try_from(settings) {
        flatten("", &t, &mut flat);
    }
    let mut defaults = Vec::new();
    if let Ok(toml::Value::Table(t)) = toml::Value::try_from(Settings::default()) {
        flatten("", &t, &mut defaults);
    }
    KEYS.iter()
        .map(|info| {
            let value = flat.iter().find(|(k, _)| k == info.key).map(|(_, v)| v);
            let default = defaults.iter().find(|(k, _)| k == info.key).map(|(_, v)| v);
            let text = match value {
                None => "(unset)".to_owned(),
                Some(_) if info.key == "mail.password" || info.key == "storage.s3_secret_key" => {
                    "***".to_owned()
                }
                Some(v) => v.to_string(),
            };
            let source = match sources {
                Some(sources) => sources
                    .get(info.key)
                    .cloned()
                    .unwrap_or(Source::Default)
                    .to_string(),
                None if value == default => "default".to_owned(),
                None => "configuration".to_owned(),
            };
            cove_core::system::FixedSetting {
                key: info.key.to_owned(),
                value: text,
                source,
                description: info.description.to_owned(),
            }
        })
        .collect()
}

impl Loaded {
    /// [`fixed_settings`] with the recorded sources.
    pub fn fixed_settings(&self) -> Vec<cove_core::system::FixedSetting> {
        fixed_settings(&self.settings, Some(&self.sources))
    }
}

/// The page `docs/config.md`, generated from [`KEYS`] and the defaults.
pub fn docs_markdown() -> String {
    let mut flat = Vec::new();
    flatten("", &sample_table(), &mut flat);
    let mut defaults = Vec::new();
    if let Ok(toml::Value::Table(t)) = toml::Value::try_from(Settings::default()) {
        flatten("", &t, &mut defaults);
    }
    let mut out = String::from(
        "# Configuration\n\n\
<!-- Generated from crates/ferabido-cove/src/config.rs. Do not edit; run `just docs`. -->\n\n\
Nothing is required: the defaults start a server on port 3000 with the data directory `./data`.\n\n\
Settings are layered; later layers win:\n\n\
1. Built-in defaults.\n\
2. A TOML file: `--config <path>` or `COVE_CONFIG`; without them `./config.toml` if it exists. A named file\n\
   that does not exist is an error.\n\
3. Environment variables `COVE_*`.\n\
4. Command line flags.\n\n\
Unknown keys in the file and unknown `COVE_*` variables are errors, with a suggestion. Variables with the\n\
prefixes `COVE_TEST_`, `COVE_BUILD_` and `COVE_DEV_` are ignored. `ferabido-cove config show` prints every\n\
effective value and its source.\n\n\
| TOML key | Environment variable | Flag | Type | Default | Description |\n\
|---|---|---|---|---|---|\n",
    );
    for info in KEYS {
        let default = defaults
            .iter()
            .find(|(k, _)| k == info.key)
            .map_or_else(|| "unset".to_owned(), |(_, v)| format!("`{v}`"));
        let flag = info.flag.map_or_else(|| "-".to_owned(), |f| format!("`--{f}`"));
        out.push_str(&format!(
            "| `{}` | `{}` | {} | {} | {} | {} |\n",
            info.key,
            info.env_name(),
            flag,
            info.ty,
            default,
            info.description
        ));
    }
    out.push_str(
        "\n`--config <path>` is a flag without a setting; the file is read before the settings are merged.\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    fn input(dir: &tempfile::TempDir) -> LoadInput {
        LoadInput {
            default_config_file: dir.path().join("config.toml"),
            ..LoadInput::default()
        }
    }

    #[test]
    fn keys_match_structs() {
        let mut flat = Vec::new();
        flatten("", &sample_table(), &mut flat);
        let mut from_struct: Vec<String> = flat.into_iter().map(|(k, _)| k).collect();
        let mut from_table: Vec<String> = KEYS.iter().map(|k| k.key.to_owned()).collect();
        from_struct.sort();
        from_table.sort();
        assert_eq!(from_struct, from_table);
    }

    #[test]
    fn defaults_when_nothing_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = Settings::load(&input(&dir)).unwrap();
        assert_eq!(loaded.settings, Settings::default());
        assert_eq!(loaded.settings.http.listen.port(), 3000);
        assert_eq!(loaded.settings.data_dir, PathBuf::from("./data"));
        assert!(
            KEYS.iter()
                .all(|k| loaded.sources.get(k.key) == Some(&Source::Default))
        );
        assert!(loaded.config_file.is_none());
    }

    #[test]
    fn precedence_file_env_flag() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(
            &file,
            "data_dir = \"/file\"\nbase_url = \"https://file\"\n[http]\nlisten = \"127.0.0.1:1111\"\nrequest_timeout_secs = 5\n",
        )
        .unwrap();
        let mut i = input(&dir);
        i.env = env(&[
            ("COVE_HTTP_LISTEN", "127.0.0.1:2222"),
            ("COVE_BASE_URL", "https://env"),
            ("COVE_INTERFACES_WEB", "false"),
            ("PATH", "/bin"),
        ]);
        i.flags.listen = Some("127.0.0.1:3333".into());
        let l = Settings::load(&i).unwrap();
        assert_eq!(l.settings.http.listen, "127.0.0.1:3333".parse().unwrap());
        assert_eq!(
            l.sources.get("http.listen"),
            Some(&Source::Flag("--listen".into()))
        );
        assert_eq!(l.settings.base_url.as_deref(), Some("https://env"));
        assert_eq!(
            l.sources.get("base_url"),
            Some(&Source::Env("COVE_BASE_URL".into()))
        );
        assert_eq!(l.settings.data_dir, PathBuf::from("/file"));
        assert_eq!(l.sources.get("data_dir"), Some(&Source::File(file.clone())));
        assert_eq!(l.settings.http.request_timeout_secs, 5);
        assert!(!l.settings.interfaces.web);
        assert_eq!(l.sources.get("log.level"), Some(&Source::Default));
        let shown = l.show();
        assert!(shown.contains("http.listen"));
        assert!(shown.contains("(flag --listen)"));
        assert!(shown.contains("(env COVE_BASE_URL)"));
        assert!(shown.contains(&format!("(file {})", file.display())));
    }

    #[test]
    fn lists_come_from_files_and_comma_separated_variables() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(
            &file,
            "[mcp]\nallowed_origins = [\"https://a.example\"]\ncall_timeout_secs = 5\n",
        )
        .unwrap();
        let l = Settings::load(&input(&dir)).unwrap();
        assert_eq!(l.settings.mcp.allowed_origins, ["https://a.example"]);
        assert_eq!(l.settings.mcp.call_timeout_secs, 5);

        let mut i = input(&dir);
        i.env = env(&[(
            "COVE_MCP_ALLOWED_ORIGINS",
            "https://b.example, http://localhost:*,",
        )]);
        let l = Settings::load(&i).unwrap();
        assert_eq!(
            l.settings.mcp.allowed_origins,
            ["https://b.example", "http://localhost:*"]
        );
        assert_eq!(
            l.sources.get("mcp.allowed_origins"),
            Some(&Source::Env("COVE_MCP_ALLOWED_ORIGINS".into()))
        );
    }

    #[test]
    fn unknown_file_key_suggests() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[http]\nlisen = \"127.0.0.1:1\"\n").unwrap();
        let err = Settings::load(&input(&dir)).unwrap_err().to_string();
        assert!(err.contains("unknown key `http.lisen`"), "{err}");
        assert!(err.contains(&file.display().to_string()), "{err}");
        assert!(err.contains("did you mean `http.listen`?"), "{err}");
    }

    #[test]
    fn unknown_env_is_an_error_but_reserved_prefixes_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let mut i = input(&dir);
        i.env = env(&[("COVE_HTTP_LISTN", "x")]);
        let err = Settings::load(&i).unwrap_err().to_string();
        assert!(
            err.contains("COVE_HTTP_LISTN") && err.contains("did you mean `COVE_HTTP_LISTEN`?"),
            "{err}"
        );

        i.env = env(&[
            ("COVE_TEST_PORT", "1"),
            ("COVE_BUILD_X", "1"),
            ("COVE_DEV_UPDATE_DOCS", "1"),
        ]);
        assert!(Settings::load(&i).is_ok());
    }

    #[test]
    fn the_form_of_german_is_formal_by_default_and_must_be_a_form_of_the_catalogues() {
        let dir = tempfile::tempdir().unwrap();
        let mut i = input(&dir);
        assert_eq!(Settings::load(&i).unwrap().settings.ui.german_address, "formal");
        i.env = env(&[("COVE_UI_GERMAN_ADDRESS", "informal")]);
        let loaded = Settings::load(&i).unwrap();
        assert_eq!(loaded.settings.ui.german_address, "informal");
        assert_eq!(
            loaded.settings.ui.policy().german_address.as_deref(),
            Some("informal")
        );
        i.env = env(&[("COVE_UI_GERMAN_ADDRESS", "du")]);
        let err = Settings::load(&i).unwrap_err().to_string();
        assert!(
            err.contains("ui.german_address") && err.contains("formal, informal"),
            "{err}"
        );
    }

    #[test]
    fn invalid_values_name_key_and_source() {
        let dir = tempfile::tempdir().unwrap();
        let mut i = input(&dir);
        i.env = env(&[("COVE_INTERFACES_MCP", "maybe")]);
        let err = Settings::load(&i).unwrap_err().to_string();
        assert!(
            err.contains("interfaces.mcp") && err.contains("COVE_INTERFACES_MCP"),
            "{err}"
        );
        i.env = env(&[("COVE_HTTP_LISTEN", "nonsense")]);
        assert!(Settings::load(&i).is_err());
        i.env = env(&[("COVE_LOG_FORMAT", "xml")]);
        assert!(Settings::load(&i).is_err());
    }

    #[test]
    fn config_file_selection() {
        let dir = tempfile::tempdir().unwrap();
        let named = dir.path().join("other.toml");
        let mut i = input(&dir);
        i.config_file = Some(named.clone());
        assert!(matches!(Settings::load(&i), Err(ConfigError::MissingFile(_))));
        i.config_file = None;
        i.env = env(&[("COVE_CONFIG", named.to_str().unwrap())]);
        assert!(matches!(Settings::load(&i), Err(ConfigError::MissingFile(_))));
        std::fs::write(&named, "data_dir = \"/x\"\n").unwrap();
        let l = Settings::load(&i).unwrap();
        assert_eq!(l.settings.data_dir, PathBuf::from("/x"));
        assert_eq!(l.config_file, Some(named));
    }

    #[test]
    fn bootstrap_settings_come_from_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let mut i = input(&dir);
        i.env = env(&[
            ("COVE_BOOTSTRAP_ADMIN_NAME", "root"),
            ("COVE_BOOTSTRAP_ADMIN_EMAIL", "root@example.com"),
            ("COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE", "/run/secrets/password"),
            ("COVE_BOOTSTRAP_TOKEN_FILE", "/data/bootstrap-token"),
        ]);
        let l = Settings::load(&i).unwrap();
        assert_eq!(
            l.settings.bootstrap,
            BootstrapSettings {
                admin_name: Some("root".into()),
                admin_email: Some("root@example.com".into()),
                admin_password_file: Some(PathBuf::from("/run/secrets/password")),
                token_file: Some(PathBuf::from("/data/bootstrap-token")),
            }
        );
        assert!(l.show().contains("(env COVE_BOOTSTRAP_TOKEN_FILE)"));
    }

    #[test]
    fn the_mail_password_comes_from_the_environment_and_is_never_shown() {
        let dir = tempfile::tempdir().unwrap();
        let mut i = input(&dir);
        i.env = env(&[
            ("COVE_MAIL_ENABLED", "true"),
            ("COVE_MAIL_HOST", "smtp.example.org"),
            ("COVE_MAIL_SECURITY", "tls"),
            ("COVE_MAIL_USER", "mailer"),
            ("COVE_MAIL_PASSWORD", "hunter2-secret"),
        ]);
        let l = Settings::load(&i).unwrap();
        let mail = &l.settings.mail;
        assert!(mail.enabled);
        assert_eq!(mail.security, MailSecurity::Tls);
        assert_eq!(mail.password.as_deref(), Some("hunter2-secret"));
        let shown = l.show();
        assert!(!shown.contains("hunter2-secret"), "{shown}");
        assert!(
            shown.contains("mail.password") && shown.contains("\"***\""),
            "{shown}"
        );
        assert!(!format!("{mail:?}").contains("hunter2-secret"));
        // Unset it stays unset.
        let shown = Settings::load(&input(&dir)).unwrap().show();
        assert!(shown.contains("mail.password") && shown.contains("(unset)"));
    }

    #[test]
    fn env_names_follow_key_paths() {
        assert_eq!(env_name("data_dir"), "COVE_DATA_DIR");
        assert_eq!(
            env_name("http.request_timeout_secs"),
            "COVE_HTTP_REQUEST_TIMEOUT_SECS"
        );
    }
}
