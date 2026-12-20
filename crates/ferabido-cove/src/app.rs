//! Starting and stopping an instance: the data directory, the store, the services and the HTTP server,
//! wired together.
//!
//! [`Instance::start`] opens the data directory (taking the instance lock), opens the store (applying the
//! migrations), binds the HTTP listener, builds the service context ([`Ctx`]: store, repository storage
//! with its git executor, base URL, event bus with its subscribers, clock; built by `build_ctx`, which the
//! admin command line shares), creates the first administrator from the bootstrap settings
//! ([`crate::bootstrap`]), builds the MCP server ([`cove_mcp`]), opens the control socket
//! ([`crate::control`], which also carries local administrator MCP sessions), mounts the MCP endpoint
//! `/mcp` when `interfaces.mcp` is on, the web UI (`cove-web`) at `/` when `interfaces.web` is on
//! (and the crate feature `web` compiled it in) and serves in a background task. The returned [`Instance`] is
//! the handle of the running server; [`Instance::shutdown`] stops it gracefully. The binary and the test
//! harness (`cove-test`) both start the server this way.
//!
//! Start-up does nothing expensive: the target is under 100 ms to ready on a warm machine
//! (docs/concept/07-setup-and-operations.md).

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;

use axum::Router;
use cove_auth_web::{AuthWeb, AuthWebConfig, CookieMode};
use std::sync::Arc;

use cove_core::notifications::Notifier;
use cove_core::oauth::ClientMetadataFetcher;
use cove_core::setup::SetupToken;
use cove_core::{Ctx, CtxError, EventBus};
use cove_git::{ExecutorOptions, GitExecutor, RepoStorage};
use cove_mcp::{Mcp, McpConfig};
use cove_store::{Store, StoreError, StoreOptions};
use cove_transport::ssh::{
    GitOverSsh, KeyService, RefuseExec, SshAuthenticator, SshConfig, SshExecHandler, SshServer,
};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::bootstrap;
use crate::client_metadata::SafeFetcher;
use crate::config::{ConfigError, Settings};
use crate::control::ControlServer;
use crate::datadir::{DataDir, DataDirError};
use crate::http;
use crate::limits;
use crate::logging::LoggingError;
use crate::proxy::TrustedProxies;

/// Why an instance could not start. The messages name the path or address involved; the cause is the
/// [`source`](std::error::Error::source), so print the whole chain (`error: <message>: <cause>`).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StartError {
    /// The settings could not be loaded.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// Logging could not be set up (an invalid `log.level`).
    #[error(transparent)]
    Logging(#[from] LoggingError),
    /// The data directory could not be opened, or another instance holds its lock.
    #[error(transparent)]
    DataDir(#[from] DataDirError),
    /// The database could not be opened or migrated.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The `database.*` settings do not fit this build (SQLite or PostgreSQL).
    #[error("database settings: {0}")]
    Database(String),
    /// The service context could not be built (its instance parameters could not be read).
    #[error("cannot set up the services")]
    Services(#[from] CtxError),
    /// The first administrator could not be created from the `bootstrap.*` settings.
    #[error("cannot create the administrator from the bootstrap settings: {0}")]
    Bootstrap(String),
    /// The first-run setup could not be prepared.
    #[error("cannot prepare the first-run setup: {0}")]
    Setup(#[source] cove_core::Error),
    /// The SSH server could not start (host keys, listener).
    #[error(transparent)]
    Ssh(#[from] cove_transport::ssh::SshError),
    /// The HTTP listener could not be bound.
    #[error("cannot listen on {addr}")]
    Bind {
        /// The configured address.
        addr: SocketAddr,
        /// The cause, for example "address already in use".
        #[source]
        source: io::Error,
    },
    /// Another start-up step failed on the operating system.
    #[error("{what}")]
    Io {
        /// What was attempted.
        what: &'static str,
        /// The cause.
        #[source]
        source: io::Error,
    },
}

/// A running instance: holds the data directory lock, the store, the service context and the HTTP server
/// task.
///
/// Stop it with [`Instance::shutdown`]. Dropping it without a shutdown also stops the HTTP server (in the
/// background, without waiting) and releases the lock, but does not close the store cleanly.
#[derive(Debug)]
pub struct Instance {
    settings: Settings,
    local_addr: SocketAddr,
    store: Store,
    ctx: Ctx,
    git: GitExecutor,
    // The MCP server: at `/mcp` when `interfaces.mcp` is on, and always for the local administrator
    // sessions over the control socket. Stopped first at shutdown, so open event streams and sessions do
    // not hold the HTTP server's drain.
    mcp: Mcp,
    // The built-in SSH server, when `ssh.enabled`.
    ssh: Option<SshServer>,
    // The one-time token of the first-run setup page: in memory only, while the instance has no
    // administrator and serves the web UI.
    setup_token: Option<SetupToken>,
    // The background job workers and the scheduler (E01.11), stopped at shutdown.
    jobs: Option<cove_jobs::Runner<Ctx>>,
    // Set when the shutdown begins: `/readyz` answers 503 from then on.
    draining: Arc<std::sync::atomic::AtomicBool>,
    // Whether the HTTP server speaks TLS.
    tls: bool,
    // The plain-HTTP listener that redirects to HTTPS (`http.redirect_listen`).
    redirect: Option<(oneshot::Sender<()>, JoinHandle<io::Result<()>>)>,
    stop: Option<oneshot::Sender<()>>,
    serve: Option<JoinHandle<io::Result<()>>>,
    // Dropping it removes the socket file, before the lock is released.
    control: Option<ControlServer>,
    // Declared last: dropped after the store, so the lock is released last.
    data_dir: DataDir,
}

/// What a caller may replace when starting an instance (the harness does; the binary does not).
#[derive(Clone, Default)]
pub struct StartOptions {
    /// How client ID metadata documents are fetched. Default: [`SafeFetcher`].
    pub client_metadata_fetcher: Option<Arc<dyn ClientMetadataFetcher>>,
    /// Sees every event after its commit (the harness collects them to assert on). Default: none.
    pub event_observer: Option<EventObserver>,
    /// Who owns an SSH key. Default: the key service (`cove_core::ssh_keys`).
    pub ssh_authenticator: Option<Arc<dyn SshAuthenticator>>,
    /// Runs the commands of SSH clients. Default: git over SSH ([`GitOverSsh`]), or [`RefuseExec`] when `interfaces.git` is off.
    pub ssh_exec: Option<Arc<dyn SshExecHandler>>,
    /// The HTTP client of the authentication sources. Default: [`crate::external_http::ReqwestHttp`].
    pub external_http: Option<Arc<dyn cove_core::auth_sources::ExternalHttp>>,
    /// The LDAP client of the authentication sources. Default: [`crate::directory_client::Ldap3Connector`].
    pub ldap_connector: Option<Arc<dyn cove_core::auth_sources::LdapConnector>>,
    /// The SMTP client of the authentication sources. Default: [`crate::directory_client::LettreSmtpAuth`].
    pub smtp_authenticator: Option<Arc<dyn cove_core::auth_sources::SmtpAuthenticator>>,
    /// The settings with their sources for the administration pages. Default: derived from the settings
    /// (a value that differs from the default is shown as `configuration`).
    pub fixed_settings: Option<Vec<cove_core::system::FixedSetting>>,
}

/// A function that is called with every event, inline after the commit; it must not block.
pub type EventObserver = Arc<dyn Fn(&cove_core::events::Envelope) + Send + Sync>;

impl std::fmt::Debug for StartOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartOptions")
            .field("client_metadata_fetcher", &self.client_metadata_fetcher.is_some())
            .field("event_observer", &self.event_observer.is_some())
            .field("ssh_authenticator", &self.ssh_authenticator.is_some())
            .field("ssh_exec", &self.ssh_exec.is_some())
            .field("external_http", &self.external_http.is_some())
            .field("ldap_connector", &self.ldap_connector.is_some())
            .field("smtp_authenticator", &self.smtp_authenticator.is_some())
            .field("fixed_settings", &self.fixed_settings.is_some())
            .finish()
    }
}

impl Instance {
    /// Opens the data directory and the store, binds `settings.http.listen` (port 0 picks a free port) and
    /// starts serving. Returns when the server accepts connections.
    pub async fn start(settings: &Settings) -> Result<Instance, StartError> {
        Self::start_with(settings, StartOptions::default()).await
    }

    /// Like [`start`](Self::start) with replaceable parts ([`StartOptions`]).
    pub async fn start_with(settings: &Settings, options: StartOptions) -> Result<Instance, StartError> {
        let started = std::time::Instant::now();
        let data_dir = DataDir::open(&settings.data_dir)?;
        let store = Store::open(store_options(settings, &data_dir)?).await?;

        let server = match http::Server::bind(&settings.http).await {
            Ok(server) => server,
            Err(source) => {
                store.close().await;
                return Err(StartError::Bind {
                    addr: settings.http.listen,
                    source,
                });
            }
        };
        let local_addr = match server.local_addr() {
            Ok(addr) => addr,
            Err(source) => {
                store.close().await;
                return Err(StartError::Io {
                    what: "cannot read the address of the HTTP listener",
                    source,
                });
            }
        };
        let fetcher = options
            .client_metadata_fetcher
            .unwrap_or_else(|| Arc::new(SafeFetcher::new()));
        let (ctx, git) = match build_ctx(
            settings,
            &data_dir,
            &store,
            local_addr,
            Some(fetcher),
            options.event_observer,
            Connectors {
                http: options.external_http,
                ldap: options.ldap_connector,
                smtp: options.smtp_authenticator,
                fixed: options.fixed_settings,
            },
        )
        .await
        {
            Ok(built) => built,
            Err(error) => {
                store.close().await;
                return Err(error.into());
            }
        };
        if let Err(message) = bootstrap::at_start(settings, &ctx).await {
            store.close().await;
            return Err(StartError::Bootstrap(message));
        }
        let mcp = build_mcp(settings, &ctx);
        let control = match ControlServer::start(data_dir.root(), ctx.clone(), mcp.clone()) {
            Ok(control) => control,
            Err(source) => {
                store.close().await;
                return Err(StartError::Io {
                    what: "cannot create the control socket",
                    source,
                });
            }
        };

        let ssh = if settings.ssh.enabled {
            let authenticator = options
                .ssh_authenticator
                .unwrap_or_else(|| Arc::new(KeyService::new(ctx.clone())));
            let exec = options.ssh_exec.unwrap_or_else(|| {
                if settings.interfaces.git {
                    Arc::new(GitOverSsh::new(ctx.clone()))
                } else {
                    Arc::new(RefuseExec)
                }
            });
            match SshServer::start(ssh_config(settings, &data_dir), authenticator, exec).await {
                Ok(server) => {
                    ctx.set_ssh_advertisement(Some(ssh_advertisement(settings, server.local_addr())));
                    Some(server)
                }
                Err(error) => {
                    control.shutdown(std::time::Duration::from_secs(1)).await;
                    store.close().await;
                    return Err(error.into());
                }
            }
        } else {
            None
        };

        let mut routes = Router::new();
        // Git over HTTP (fetch; push follows in E06.3), the paths `/{owner}/{repo}[.git]/...`.
        if settings.interfaces.git {
            routes = routes.merge(cove_transport::smart_http::router(ctx.clone()));
            // The package registry (generic packages, OCI container registry) shares the git interface switch.
            routes = routes.merge(cove_transport::packages::router(ctx.clone()));
            routes = routes.merge(cove_transport::lfs::router(ctx.clone()));
        }
        // The runner protocol of Actions (E22.1): runners authenticate themselves, it is no interface that
        // can be switched off separately.
        routes = routes.merge(cove_transport::runner::router(ctx.clone()));
        // The artifact and cache services the jobs call (E22.8, E22.9): they carry their own tokens.
        routes = routes.merge(cove_transport::results::router(ctx.clone()));
        if settings.interfaces.mcp {
            routes = routes.merge(mcp.router());
        }
        // The REST API (Gitea's `/api/v1`) and its description.
        if settings.interfaces.api {
            let base_url = ctx.base_url();
            routes = routes.merge(cove_api::router(
                ctx.clone(),
                cove_api::ApiConfig::for_base_url(&base_url),
            ));
        }
        #[cfg_attr(not(feature = "web"), allow(unused_mut))]
        let mut auth = build_auth_web(&ctx);
        match crate::reverse_proxy::HeaderAuth::from_settings(&settings.auth.reverse_proxy) {
            Ok(Some(proxy_auth)) => {
                tracing::info!("reverse-proxy authentication is on for the web interface");
                auth = auth.with_reverse_proxy(Arc::new(proxy_auth));
            }
            Ok(None) => {}
            Err((key, message)) => {
                store.close().await;
                return Err(StartError::Config(ConfigError::InvalidValue {
                    key: key.to_owned(),
                    origin: crate::config::Source::Default,
                    message,
                }));
            }
        }
        #[cfg_attr(not(feature = "web"), allow(unused_mut))]
        let mut setup_token = None;
        #[cfg(feature = "web")]
        if settings.interfaces.web {
            match new_setup_token(&ctx).await {
                Ok(token) => setup_token = token,
                Err(error) => {
                    store.close().await;
                    return Err(StartError::Setup(error));
                }
            }
            // The web UI; its pages sit behind the session layer (viewer, CSRF), its fallback does not.
            auth = cove_web::styled(auth);
            let web = cove_web::router(ctx.clone(), auth.clone(), setup_token.clone());
            routes = routes.merge(web);
        }
        // Sign-in, sign-out and consent: for the web UI and for OAuth of MCP clients (M18).
        if settings.interfaces.web || settings.interfaces.mcp {
            routes = routes.merge(auth.router());
        }
        // Health and metrics (E14.7).
        let draining = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let requests = Arc::new(crate::observe::Requests::default());
        let metrics_token = match &settings.metrics.token_file {
            Some(path) if settings.metrics.enabled => match std::fs::read_to_string(path) {
                Ok(text) => Some(text.trim().to_owned()),
                Err(source) => {
                    store.close().await;
                    return Err(StartError::Config(ConfigError::InvalidValue {
                        key: "metrics.token_file".to_owned(),
                        origin: crate::config::Source::Default,
                        message: format!("cannot read {}: {source}", path.display()),
                    }));
                }
            },
            _ => None,
        };
        let observe = crate::observe::Observe::new(
            ctx.clone(),
            requests.clone(),
            draining.clone(),
            settings.metrics.enabled,
            metrics_token,
        );
        // Under a sub-path (`base_url = "https://host/forge"`) every route answers below the prefix as well
        // as the health endpoints at the root, so a proxy may forward with or without stripping it.
        routes = match base_path(settings) {
            Some(prefix) => Router::new()
                .nest(
                    &prefix,
                    routes
                        .merge(crate::observe::router(observe.clone()))
                        .route("/healthz", axum::routing::get(http::healthz)),
                )
                .merge(crate::observe::router(observe)),
            None => routes.merge(crate::observe::router(observe)),
        };
        routes = routes.layer(axum::middleware::from_fn_with_state(
            requests,
            crate::observe::count,
        ));
        let proxies = match TrustedProxies::parse(&settings.http.trusted_proxies) {
            Ok(proxies) => proxies,
            Err(message) => {
                store.close().await;
                return Err(StartError::Config(ConfigError::InvalidValue {
                    key: "http.trusted_proxies".to_owned(),
                    origin: crate::config::Source::Default,
                    message,
                }));
            }
        };
        let guard = Arc::new(limits::Guard::new(proxies, &settings.rate_limit));
        let router = http::router_secured(
            routes,
            &settings.http,
            Some(guard),
            Some(Arc::new(crate::headers::SecurityHeaders::new(settings))),
        );
        let tls = server.is_tls();
        let redirect = match settings.http.redirect_listen {
            Some(addr) if tls => match tokio::net::TcpListener::bind(addr).await {
                Ok(listener) => {
                    let (stop, stopped) = oneshot::channel::<()>();
                    let base_url = settings.base_url.clone();
                    let task = tokio::spawn(crate::tls::serve_redirect(
                        listener,
                        base_url,
                        local_addr.port(),
                        async move {
                            let _ = stopped.await;
                        },
                    ));
                    Some((stop, task))
                }
                Err(source) => {
                    store.close().await;
                    return Err(StartError::Bind { addr, source });
                }
            },
            _ => None,
        };
        let (stop, stopped) = oneshot::channel::<()>();
        // The shutdown future completes on `shutdown` and also when the handle is dropped.
        let serve = tokio::spawn(server.serve(router, async move {
            let _ = stopped.await;
        }));

        tracing::info!(
            addr = %local_addr,
            data_dir = %data_dir.root().display(),
            created = data_dir.created(),
            schema_version = store.migration_report().schema_version,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "instance started"
        );
        let jobs = crate::jobs::start(&ctx, store.clone(), settings)
            .await
            .map_err(StartError::Store)?;
        Ok(Instance {
            settings: settings.clone(),
            local_addr,
            store,
            ctx,
            git,
            mcp,
            ssh,
            setup_token,
            jobs: Some(jobs),
            draining,
            tls,
            redirect,
            stop: Some(stop),
            serve: Some(serve),
            control: Some(control),
            data_dir,
        })
    }

    /// The address the SSH server is bound to; `None` when `ssh.enabled` is off.
    pub fn ssh_addr(&self) -> Option<SocketAddr> {
        self.ssh.as_ref().map(SshServer::local_addr)
    }

    /// The `SHA256:...` fingerprints of the SSH host keys; empty when `ssh.enabled` is off.
    pub fn ssh_host_key_fingerprints(&self) -> Vec<String> {
        self.ssh
            .as_ref()
            .map(|ssh| ssh.host_key_fingerprints().to_vec())
            .unwrap_or_default()
    }

    /// The one-time token of the first-run setup page; `None` when the instance has an administrator or
    /// serves no web UI. Kept in memory only: the banner prints it, nothing stores it.
    pub fn setup_token(&self) -> Option<&str> {
        self.setup_token.as_ref().map(SetupToken::expose)
    }

    /// The address the HTTP server is bound to (with the real port when port 0 was configured).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// `http://<local address>`, the URL the HTTP server answers on.
    pub fn http_url(&self) -> String {
        format!(
            "{}://{}",
            if self.tls { "https" } else { "http" },
            self.local_addr
        )
    }

    /// The store of this instance.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The service context: the way to the services for the interfaces, the command line and tests.
    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// The opened data directory.
    pub fn data_dir(&self) -> &DataDir {
        &self.data_dir
    }

    /// The MCP server of the instance (served at `/mcp` when `interfaces.mcp` is on).
    pub fn mcp(&self) -> &Mcp {
        &self.mcp
    }

    /// What the job workers did since the start (`None` after shutdown began).
    pub fn job_metrics(&self) -> Option<cove_jobs::Metrics> {
        self.jobs.as_ref().map(cove_jobs::Runner::metrics)
    }

    /// The settings the instance was started with.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Stops the instance gracefully: stops accepting, lets requests in flight finish for at most
    /// `http.shutdown_grace_secs` (control socket requests as long again), waits as long again for running
    /// event subscribers, closes the store, removes the control socket and releases the data directory
    /// lock.
    pub async fn shutdown(mut self) -> io::Result<()> {
        self.draining.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some((stop, task)) = self.redirect.take() {
            let _ = stop.send(());
            let _ = task.await;
        }
        self.mcp.shutdown();
        if let Some(ssh) = self.ssh.take() {
            ssh.shutdown().await;
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let served = match self.serve.take() {
            Some(task) => match task.await {
                Ok(result) => result,
                Err(e) => Err(io::Error::other(format!("the HTTP server task failed: {e}"))),
            },
            None => Ok(()),
        };
        let grace = std::time::Duration::from_secs(self.settings.http.shutdown_grace_secs);
        if let Some(control) = self.control.take() {
            control.shutdown(grace).await;
        }
        if tokio::time::timeout(grace, self.ctx.events().wait_idle())
            .await
            .is_err()
        {
            tracing::warn!(
                running = self.ctx.events().running_tasks(),
                "event subscribers still running at shutdown"
            );
        }
        // Running jobs finish (for at most the grace period); the rest runs again at the next start.
        if let Some(jobs) = self.jobs.take() {
            jobs.stop().await;
        }
        // Running git calls finish; nothing new starts.
        self.git.close();
        self.store.close().await;
        let root: PathBuf = self.data_dir.root().to_owned();
        drop(self);
        tracing::info!(data_dir = %root.display(), "instance stopped");
        served
    }
}

/// The path of `base_url` without a trailing slash (`/forge`), when the instance is hosted under one.
pub fn base_path(settings: &Settings) -> Option<String> {
    let url = url::Url::parse(settings.base_url.as_deref()?).ok()?;
    let path = url.path().trim_end_matches('/');
    (!path.is_empty()).then(|| path.to_owned())
}

/// The clients of the authentication sources an instance is built with; `None` takes the server's own.
#[derive(Default)]
pub(crate) struct Connectors {
    pub(crate) http: Option<Arc<dyn cove_core::auth_sources::ExternalHttp>>,
    pub(crate) ldap: Option<Arc<dyn cove_core::auth_sources::LdapConnector>>,
    pub(crate) smtp: Option<Arc<dyn cove_core::auth_sources::SmtpAuthenticator>>,
    pub(crate) fixed: Option<Vec<cove_core::system::FixedSetting>>,
}

/// Builds the service context of an instance on its opened data directory and store, with the git executor
/// behind its repository storage. The server ([`Instance::start`], with the bound address) and the admin
/// command line on a stopped instance ([`crate::admin`], with the configured listen address) both build it
/// here, so they run the services with the same parameters and subscribers.
pub(crate) async fn build_ctx(
    settings: &Settings,
    data_dir: &DataDir,
    store: &Store,
    addr: SocketAddr,
    fetcher: Option<Arc<dyn ClientMetadataFetcher>>,
    observer: Option<EventObserver>,
    connectors: Connectors,
) -> Result<(Ctx, GitExecutor), CtxError> {
    let git = GitExecutor::new(git_options(settings));
    let repos = RepoStorage::new(git.clone(), data_dir.repos_dir(), data_dir.trash_dir());
    // A configured base URL wins; else the one the web setup stored; else one derived from the address.
    let notifier = Notifier::new();
    let languages = cove_core::languages::LanguageTracker::new();
    let actions = cove_core::actions::runs::RunTracker::new();
    let mut builder = Ctx::builder(store.clone())
        .repositories(repos)
        .fallback_base_url(base_url(settings, addr))
        .events(event_bus(observer, &notifier, &languages, &actions))
        .sign_in_limits(sign_in_limits(settings))
        .mail(crate::mail::policy(settings))
        .ui(settings.ui.policy())
        .last_commits(settings.last_commits.policy())
        .fixed_settings(
            connectors
                .fixed
                .clone()
                .unwrap_or_else(|| crate::config::fixed_settings(settings, None)),
        );
    if settings
        .base_url
        .as_deref()
        .is_some_and(|url| !url.trim_end_matches('/').is_empty())
    {
        builder = builder.base_url(base_url(settings, addr));
    }
    if let Some(fetcher) = fetcher {
        builder = builder.client_metadata_fetcher(fetcher);
    }
    if let Some(store) = settings
        .storage
        .object_store(data_dir.attachments_dir().join("tmp"))
        .map_err(CtxError::Config)?
    {
        builder = builder.object_store(store);
    }
    let block_internal = settings.auth.block_internal_addresses;
    builder = builder
        .external_http(
            connectors
                .http
                .unwrap_or_else(|| Arc::new(crate::external_http::ReqwestHttp::new(block_internal))),
        )
        .ldap_connector(
            connectors
                .ldap
                .unwrap_or_else(|| Arc::new(crate::directory_client::Ldap3Connector::new(block_internal))),
        )
        .smtp_authenticator(
            connectors
                .smtp
                .unwrap_or_else(|| Arc::new(crate::directory_client::LettreSmtpAuth::new(block_internal))),
        );
    let sender = Arc::new(crate::webhook_sender::ReqwestWebhookSender::new(
        &settings.webhooks.allowed_hosts,
    ));
    let guard_sender = sender.clone();
    let lfs_sender = sender.clone();
    let ssh_dialer = crate::ssh_client::RusshDialer::new(
        tokio::runtime::Handle::current(),
        Arc::new(move |host, port| {
            let sender = guard_sender.clone();
            Box::pin(async move { sender.resolve_host(&host, port).await })
        }),
    );
    builder = builder
        .webhook_sender(sender)
        .lfs_transfer(lfs_sender)
        .ssh_dialer(Arc::new(ssh_dialer))
        .hook_policy(settings.webhooks.policy())
        .mirror_policy(settings.mirrors.policy())
        .lfs_policy(settings.lfs.policy());
    let ctx = builder.build().await?;
    notifier.bind(&ctx);
    languages.bind(&ctx);
    actions.bind(&ctx);
    // Notification e-mails hang on the fan-out (E13.4); the sink does nothing while `mail.enabled` is off.
    cove_core::mail::attach(&notifier, &ctx);
    Ok((ctx, git))
}

/// The SSH server's configuration from `ssh.*`; the host keys live in the data directory.
fn ssh_config(settings: &Settings, data_dir: &DataDir) -> SshConfig {
    let ssh = &settings.ssh;
    let count = |n: u64| usize::try_from(n).unwrap_or(usize::MAX).max(1);
    let secs = |n: u64| std::time::Duration::from_secs(n.max(1));
    let mut config = SshConfig::new(ssh.listen, data_dir.ssh_dir());
    config.rsa_host_key = ssh.rsa_host_key;
    config.max_connections = count(ssh.max_connections);
    config.max_connections_per_address = count(ssh.max_connections_per_address);
    config.auth_timeout = secs(ssh.auth_timeout_secs);
    config.idle_timeout = secs(ssh.idle_timeout_secs);
    config.max_auth_attempts = count(ssh.max_auth_attempts);
    config.shutdown_grace = secs(settings.http.shutdown_grace_secs);
    config
}

/// Where SSH is shown to be reachable: `ssh.advertised_host` (else the host of the instance URL) and
/// `ssh.advertised_port` (else the port the server is bound to).
fn ssh_advertisement(settings: &Settings, bound: SocketAddr) -> cove_core::ssh_url::SshAdvertisement {
    let ssh = &settings.ssh;
    let host = Some(ssh.advertised_host.trim().to_owned()).filter(|host| {
        !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
    });
    let port = if ssh.advertised_port == 0 {
        bound.port()
    } else {
        ssh.advertised_port
    };
    cove_core::ssh_url::SshAdvertisement::new(host, port)
}

/// The executor's options from `git.*`.
fn git_options(settings: &Settings) -> ExecutorOptions {
    let options = ExecutorOptions::default().max_push_bytes(settings.git.max_push_bytes);
    match usize::try_from(settings.git.max_concurrent_packs) {
        Ok(0) | Err(_) => options,
        Ok(n) => options.max_concurrent_packs(n),
    }
}

/// The sign-in throttle limits from `rate_limit.sign_in_*`.
fn sign_in_limits(settings: &Settings) -> cove_core::sessions::SignInLimits {
    let r = &settings.rate_limit;
    cove_core::sessions::SignInLimits {
        account_free: r.sign_in_account_free_attempts,
        address_free: r.sign_in_address_free_attempts,
        base_delay: std::time::Duration::from_secs(r.sign_in_base_delay_secs.max(1)),
        max_delay: std::time::Duration::from_secs(r.sign_in_max_delay_secs.max(1)),
    }
}

/// The token of the first-run setup page, when the instance has no administrator yet.
#[cfg(feature = "web")]
async fn new_setup_token(ctx: &Ctx) -> Result<Option<SetupToken>, cove_core::Error> {
    if cove_core::setup::setup_needed(ctx).await? {
        Ok(Some(SetupToken::generate()?))
    } else {
        Ok(None)
    }
}

/// The public URL of the instance: `base_url` from the settings (without a trailing `/`), or derived from
/// the address the HTTP server is bound to (`http://<address>:<port>`, `localhost` for an unspecified
/// address such as `0.0.0.0`).
fn base_url(settings: &Settings, local_addr: SocketAddr) -> String {
    if let Some(url) = settings.base_url.as_deref().map(|url| url.trim_end_matches('/'))
        && !url.is_empty()
    {
        return url.to_owned();
    }
    let host = match local_addr.ip() {
        ip if ip.is_unspecified() => "localhost".to_owned(),
        std::net::IpAddr::V4(ip) => ip.to_string(),
        std::net::IpAddr::V6(ip) => format!("[{ip}]"),
    };
    format!("http://{host}:{}", local_addr.port())
}

/// The MCP server of an instance on its service context: the server's endpoint `/mcp`, the local
/// administrator session over the control socket and `ferabido-cove mcp --local` on a stopped instance (with
/// the configured listen address) all serve this one, so they offer the same tools.
pub(crate) fn build_mcp(settings: &Settings, ctx: &Ctx) -> Mcp {
    Mcp::builder(ctx.clone(), mcp_config(settings, ctx.base_url())).build()
}

/// Browser sessions over HTTP (`cove-auth-web`): the session layer and the built-in sign-in pages. Warns
/// when the instance is served over plain HTTP under a name browsers do not treat as secure, where the
/// session cookie cannot be `Secure`.
pub(crate) fn build_auth_web(ctx: &Ctx) -> AuthWeb {
    let base_url = ctx.base_url();
    let config = AuthWebConfig::for_base_url(&base_url);
    if config.cookies == CookieMode::Insecure {
        tracing::warn!(
            %base_url,
            "the base URL is plain HTTP on a name other than localhost: session cookies are sent without \
             `Secure`; serve the instance over HTTPS"
        );
    }
    AuthWeb::new(ctx.clone(), config)
}

/// The settings of the MCP server from the instance settings.
fn mcp_config(settings: &Settings, base_url: String) -> McpConfig {
    let mcp = &settings.mcp;
    let mut config = McpConfig::new(base_url);
    config.allowed_origins = mcp.allowed_origins.clone();
    config.max_request_bytes = usize::try_from(mcp.max_request_bytes).unwrap_or(usize::MAX);
    config.max_sessions = usize::try_from(mcp.max_sessions).unwrap_or(usize::MAX);
    config.session_idle = std::time::Duration::from_secs(mcp.session_idle_secs);
    config.call_timeout = std::time::Duration::from_secs(mcp.call_timeout_secs);
    config
}

/// The event bus with the subscribers of this instance, registered once at start (docs/dev/services.md).
/// The notification fan-out registers here (E13.2); statistics, webhooks and the agent event feed follow.
fn event_bus(
    observer: Option<EventObserver>,
    notifier: &Notifier,
    languages: &cove_core::languages::LanguageTracker,
    actions: &cove_core::actions::runs::RunTracker,
) -> EventBus {
    let mut builder = EventBus::builder().inline("log", |envelope| {
        tracing::debug!(
            event = envelope.event.kind(),
            actor = ?envelope.actor,
            "event"
        );
        Ok(())
    });
    if let Some(observer) = observer {
        builder = builder.inline("observer", move |envelope| {
            observer(envelope);
            Ok(())
        });
    }
    actions
        .subscribe(languages.subscribe(notifier.subscribe(builder)))
        .build()
}

/// The store options of this build from the `database.*` settings. SQLite builds use the data
/// directory's file and refuse a PostgreSQL URL; PostgreSQL builds (feature `pg-store`) need one.
pub(crate) fn store_options(settings: &Settings, data_dir: &DataDir) -> Result<StoreOptions, StartError> {
    #[allow(unused_mut)]
    let mut options = StoreOptions::new(data_dir.db_path(), data_dir.backups_dir());
    let database = &settings.database;
    #[cfg(not(feature = "pg-store"))]
    {
        if database.url.is_some() || database.url_file.is_some() {
            return Err(StartError::Database(
                "database.url is set, but this binary uses SQLite; build with the cargo feature pg-store"
                    .to_owned(),
            ));
        }
    }
    #[cfg(feature = "pg-store")]
    {
        let url = match (&database.url, &database.url_file) {
            (Some(url), _) => url.clone(),
            (None, Some(file)) => std::fs::read_to_string(file)
                .map_err(|e| {
                    StartError::Database(format!("cannot read database.url_file {}: {e}", file.display()))
                })?
                .trim()
                .to_owned(),
            (None, None) => {
                return Err(StartError::Database(
                    "this binary runs on PostgreSQL: set database.url or database.url_file".to_owned(),
                ));
            }
        };
        options.database_url = Some(url);
        options.pg_schema = database.schema.clone();
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HttpSettings;

    fn settings(dir: &std::path::Path) -> Settings {
        Settings {
            data_dir: dir.join("data"),
            http: HttpSettings {
                listen: "127.0.0.1:0".parse().unwrap(),
                shutdown_grace_secs: 5,
                ..HttpSettings::default()
            },
            ssh: crate::config::SshSettings {
                enabled: false,
                ..Default::default()
            },
            ..Settings::default()
        }
    }

    #[tokio::test]
    async fn app_starts_on_an_empty_data_directory_and_answers_healthz() {
        let tmp = tempfile::tempdir().unwrap();
        let instance = Instance::start(&settings(tmp.path())).await.unwrap();
        assert!(instance.data_dir().created());
        assert_ne!(instance.local_addr().port(), 0);
        assert!(cove_store::POSTGRES || instance.data_dir().db_path().is_file());
        assert_eq!(instance.store().migration_report().backup, None);

        let resp = reqwest::get(format!("{}/healthz", instance.http_url()))
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.text().await.unwrap(), "ok\n");
        instance.shutdown().await.unwrap();

        // The lock is released and the layout is kept: a restart adopts the directory.
        let again = Instance::start(&settings(tmp.path())).await.unwrap();
        assert!(!again.data_dir().created());
        again.shutdown().await.unwrap();
    }

    #[test]
    fn the_base_url_is_configured_or_derived_from_the_listen_address() {
        let addr = |text: &str| text.parse::<SocketAddr>().unwrap();
        let mut s = Settings::default();
        assert_eq!(base_url(&s, addr("0.0.0.0:3000")), "http://localhost:3000");
        assert_eq!(base_url(&s, addr("[::]:3000")), "http://localhost:3000");
        assert_eq!(base_url(&s, addr("127.0.0.1:4711")), "http://127.0.0.1:4711");
        assert_eq!(base_url(&s, addr("[::1]:8080")), "http://[::1]:8080");
        s.base_url = Some("https://git.example.org/".into());
        assert_eq!(base_url(&s, addr("0.0.0.0:3000")), "https://git.example.org");
        s.base_url = Some(String::new());
        assert_eq!(base_url(&s, addr("127.0.0.1:1")), "http://127.0.0.1:1");
    }

    #[tokio::test]
    async fn app_refuses_a_second_instance_on_the_same_data_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let first = Instance::start(&settings(tmp.path())).await.unwrap();
        let err = Instance::start(&settings(tmp.path())).await.unwrap_err();
        assert!(
            matches!(err, StartError::DataDir(DataDirError::Locked(_))),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains("another ferabido-cove instance is using"),
            "{err}"
        );
        first.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn app_bind_failure_releases_the_data_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = settings(tmp.path());
        s.http.listen = taken.local_addr().unwrap();
        let err = Instance::start(&s).await.unwrap_err();
        assert!(matches!(err, StartError::Bind { .. }), "{err:?}");
        assert!(
            err.to_string().starts_with("cannot listen on 127.0.0.1:"),
            "{err}"
        );
        // Nothing is left locked: the next start on another port works.
        Instance::start(&settings(tmp.path()))
            .await
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn app_drop_without_shutdown_stops_serving_and_releases_the_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let first = Instance::start(&settings(tmp.path())).await.unwrap();
        drop(first);
        Instance::start(&settings(tmp.path()))
            .await
            .unwrap()
            .shutdown()
            .await
            .unwrap();
    }
}
