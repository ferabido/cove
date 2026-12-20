//! A server inside the test process: a temporary data directory, a random port, the real wiring of the
//! binary ([`ferabido_cove::Instance`]).

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;

use std::sync::Arc;

use cove_core::Ctx;
use cove_core::events::Envelope;
use cove_core::oauth::ClientMetadataFetcher;
use cove_store::Store;
use cove_transport::ssh::{SshAuthenticator, SshExecHandler};
use ferabido_cove::config::{HttpSettings, LogFormat, LogSettings, RateLimitSettings, Settings, SshSettings};
use ferabido_cove::{EventObserver, Instance, StartError, StartOptions};
use tempfile::TempDir;

use crate::http::TestClient;
use crate::mcp::McpClient;
use crate::processes::{self, ChildProcess};

/// Set to a log filter (`debug`, `info,cove_store=debug`) to see the server's log on stderr.
pub const LOG_VAR: &str = "COVE_TEST_LOG";

/// Settings for a test server below `root`: data directory `root/data`, `127.0.0.1:0`, a short shutdown
/// grace period. The machine's `config.toml` and `COVE_*` variables are never read.
pub fn test_settings(root: &Path) -> Settings {
    Settings {
        data_dir: root.join("data"),
        http: HttpSettings {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            shutdown_grace_secs: 5,
            ..HttpSettings::default()
        },
        // SSH on a random loopback port.
        ssh: SshSettings {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            ..SshSettings::default()
        },
        // Many tests make more requests than a client may in production; the tests of the limits switch
        // them on again.
        rate_limit: rate_limit_off(),
        ..Settings::default()
    }
}

fn rate_limit_off() -> RateLimitSettings {
    RateLimitSettings {
        enabled: false,
        ..RateLimitSettings::default()
    }
}

/// Builds a [`TestServer`] with changed settings.
///
/// ```no_run
/// # async fn example() {
/// let server = cove_test::TestServer::builder()
///     .settings(|s| s.http.request_timeout_secs = 1)
///     .start()
///     .await;
/// # }
/// ```
#[derive(Debug)]
pub struct TestServerBuilder {
    root: TempDir,
    settings: Settings,
    options: StartOptions,
}

impl TestServerBuilder {
    /// The temporary directory of the server (the data directory is `root/data` unless changed).
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// Changes the settings (they start as [`test_settings`]).
    pub fn settings(mut self, change: impl FnOnce(&mut Settings)) -> Self {
        change(&mut self.settings);
        self
    }

    /// Replaces how client ID metadata documents are fetched (the server's own fetcher refuses every
    /// address a test server could be reached at).
    pub fn client_metadata_fetcher(mut self, fetcher: Arc<dyn ClientMetadataFetcher>) -> Self {
        self.options.client_metadata_fetcher = Some(fetcher);
        self
    }

    /// Replaces the lookup of SSH keys (default: no key is known, every login is refused).
    pub fn ssh_authenticator(mut self, authenticator: Arc<dyn SshAuthenticator>) -> Self {
        self.options.ssh_authenticator = Some(authenticator);
        self
    }

    /// Replaces the handler of SSH commands (default: every command is refused).
    pub fn ssh_exec(mut self, exec: Arc<dyn SshExecHandler>) -> Self {
        self.options.ssh_exec = Some(exec);
        self
    }

    /// Collects every event the server publishes into `log`.
    pub fn event_log(mut self, log: &EventLog) -> Self {
        self.options.event_observer = Some(log.observer());
        self
    }

    /// Starts the server; panics with the cause when it cannot start.
    #[track_caller]
    pub fn start(self) -> impl Future<Output = TestServer> {
        let caller = std::panic::Location::caller();
        async move {
            match self.try_start().await {
                Ok(server) => server,
                Err(e) => panic!("cannot start the test server ({caller}): {}", error_chain(&e)),
            }
        }
    }

    /// Starts the server, returning the start error instead of panicking.
    pub async fn try_start(self) -> Result<TestServer, StartError> {
        init_logging();
        let instance = Instance::start_with(&self.settings, self.options).await?;
        Ok(TestServer {
            instance: Some(instance),
            root: self.root,
        })
    }
}

/// The events a test server published, in order: pass it to [`TestServerBuilder::event_log`]. Cheap to
/// clone; clones share the list.
#[derive(Clone, Debug, Default)]
pub struct EventLog {
    events: Arc<std::sync::Mutex<Vec<Envelope>>>,
}

impl EventLog {
    /// An empty log.
    pub fn new() -> EventLog {
        EventLog::default()
    }

    fn observer(&self) -> EventObserver {
        let events = Arc::clone(&self.events);
        Arc::new(move |envelope| {
            events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(envelope.clone());
        })
    }

    /// Every event so far.
    pub fn all(&self) -> Vec<Envelope> {
        self.events.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The events of one kind (`repository.pushed`), oldest first.
    pub fn of_kind(&self, kind: &str) -> Vec<Envelope> {
        self.all()
            .into_iter()
            .filter(|e| e.event.kind() == kind)
            .collect()
    }
}

/// A running server inside the test process. Dropping it stops the server and deletes its temporary
/// directory; [`shutdown`](Self::shutdown) stops it gracefully and waits.
#[derive(Debug)]
pub struct TestServer {
    // Declared before `root`: the instance (and its lock) goes before the directory is deleted.
    instance: Option<Instance>,
    root: TempDir,
}

impl TestServer {
    /// Starts a server with [`test_settings`]; panics with the cause when it cannot start.
    #[track_caller]
    pub fn start() -> impl Future<Output = TestServer> {
        Self::builder().start()
    }

    /// A builder to change the settings first.
    pub fn builder() -> TestServerBuilder {
        let root = tempfile::Builder::new()
            .prefix("cove-server-")
            .tempdir()
            .expect("create the temporary directory of the test server");
        let settings = test_settings(root.path());
        TestServerBuilder {
            root,
            settings,
            options: StartOptions::default(),
        }
    }

    /// The running instance.
    pub fn instance(&self) -> &Instance {
        self.instance.as_ref().expect("the server is running")
    }

    /// The address the server listens on.
    pub fn addr(&self) -> SocketAddr {
        self.instance().local_addr()
    }

    /// The address the SSH server listens on; panics when `ssh.enabled` is off.
    pub fn ssh_addr(&self) -> SocketAddr {
        self.instance().ssh_addr().expect("the SSH server is enabled")
    }

    /// `http://127.0.0.1:<port>`.
    pub fn base_url(&self) -> String {
        self.instance().http_url()
    }

    /// The URL of `path` (starting with `/`).
    #[track_caller]
    pub fn url(&self, path: &str) -> String {
        assert!(path.starts_with('/'), "paths start with `/`: {path:?}");
        format!("{}{path}", self.base_url())
    }

    /// A new HTTP client for this server, with its own cookie jar.
    pub fn client(&self) -> TestClient {
        TestClient::new(self.base_url())
    }

    /// A new MCP client of this server's `/mcp` endpoint (streamable HTTP), with a bearer token when given.
    pub async fn mcp(&self, token: Option<&str>) -> McpClient {
        McpClient::connect(&self.url("/mcp"), token).await
    }

    /// The service context of the server: the way to create state in tests. Call the services of
    /// `cove-core` with it and an `Actor` (`Actor::System` to set up), then assert through an interface.
    pub fn services(&self) -> &Ctx {
        self.instance().ctx()
    }

    /// The store of the server: direct access to the database, for query counts and for tests of the
    /// database itself. Tests create state through [`services`](Self::services), not behind their back.
    pub fn store(&self) -> &Store {
        self.instance().store()
    }

    /// The data directory.
    pub fn data_dir(&self) -> &Path {
        self.instance().data_dir().root()
    }

    /// The directory of the bare repository `id` on the server, for tests that put content into it (a
    /// `git push --mirror` from a fixture).
    pub fn repo_dir(&self, id: cove_core::RepoId) -> std::path::PathBuf {
        cove_git::repo_path(self.data_dir().join("repos"), id.get())
    }

    /// The temporary directory of the server (the data directory is below it); free for test files.
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// Runs `future` and returns its output with the number of queries the server's store ran meanwhile,
    /// on any task. Use it around HTTP requests, which the server handles on its own tasks (the task-local
    /// [`count_queries`](crate::count_queries) would not see them). Exact as long as nothing else uses this
    /// server at the same time, which holds for a server of one test.
    pub async fn count_queries<F: Future>(&self, future: F) -> (F::Output, u64) {
        let before = self.store().query_total();
        let output = future.await;
        (output, self.store().query_total() - before)
    }

    /// The processes the server started (children of the test process not started by the harness).
    /// Always empty while the server keeps the no-process rule. Linux only.
    pub fn child_processes(&self) -> Vec<ChildProcess> {
        processes::unexpected_child_processes()
    }

    /// Panics, listing them, when the server has started processes.
    #[track_caller]
    pub fn assert_no_child_processes(&self) {
        processes::assert_no_child_processes();
    }

    /// Stops the server gracefully and waits: drains requests, closes the store, releases the lock. The
    /// temporary directory is deleted afterwards.
    pub async fn shutdown(mut self) {
        if let Some(instance) = self.instance.take()
            && let Err(e) = instance.shutdown().await
        {
            panic!("the test server did not shut down cleanly: {e}");
        }
    }
}

fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// With `COVE_TEST_LOG` set, logs go to stderr (not captured by the test runner).
fn init_logging() {
    if let Some(level) = std::env::var(LOG_VAR).ok().filter(|v| !v.is_empty()) {
        let settings = LogSettings {
            format: LogFormat::Text,
            level,
        };
        if let Err(e) = ferabido_cove::logging::init(&settings) {
            panic!("{LOG_VAR}: {e}");
        }
    }
}
