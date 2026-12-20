//! Tests of `ferabido-cove mcp` (E03.6): the binary with piped standard streams, spoken to in JSON-RPC like an
//! MCP client that starts a local process (initialize, tools/list, tools/call).
//!
//! - `--local` on a stopped instance (the process opens the data directory) and on a running one (a
//!   server of the harness, reached through its control socket);
//! - `--url` against the streamable HTTP endpoint of a server of the harness, with a token file.
//!
//! The binary runs in an empty working directory with a cleared environment (only `PATH`), so neither a
//! `config.toml` nor `COVE_*` variables of the machine can reach it. Every line it writes to standard
//! output must be a JSON-RPC message.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser};
use cove_core::{Actor, Ctx, Scopes};
use cove_test::TestServer;
use ferabido_cove::StartError;
use ferabido_cove::datadir::{DataDir, DataDirError};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(30);

/// A running `ferabido-cove mcp ...`; killed when dropped.
struct McpProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    stderr: std::thread::JoinHandle<String>,
    next_id: u64,
    /// Notifications received while waiting for responses.
    notifications: Vec<Value>,
}

impl Drop for McpProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl McpProcess {
    /// Starts `ferabido-cove <args>` in `cwd`.
    fn start(cwd: &Path, args: &[&str]) -> McpProcess {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferabido-cove"));
        cmd.args(args)
            .current_dir(cwd)
            .env_clear()
            .envs(std::env::vars().filter(|(key, _)| key.starts_with("COVE_TEST_POSTGRES")))
            .env("COVE_TEST_POSTGRES_OWNER_PID", std::process::id().to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = std::env::var_os("PATH") {
            cmd.env("PATH", path);
        }
        let mut child = cmd.spawn().expect("start ferabido-cove");
        let stdout = child.stdout.take().expect("piped stdout");
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut stderr = child.stderr.take().expect("piped stderr");
        let stderr = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        McpProcess {
            stdin: child.stdin.take(),
            child,
            lines,
            stderr,
            next_id: 1,
            notifications: Vec::new(),
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").expect("write to ferabido-cove");
        stdin.flush().expect("flush");
    }

    /// The next message on standard output; panics on a line that is no JSON-RPC message.
    fn receive(&mut self) -> Value {
        let line = match self.lines.recv_timeout(TIMEOUT) {
            Ok(line) => line,
            Err(_) => {
                let _ = self.child.kill();
                panic!(
                    "no message from ferabido-cove; it exited with {:?}",
                    self.child.wait()
                );
            }
        };
        let message: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("stdout carries a non-JSON line ({e}): {line:?}"));
        assert_eq!(message["jsonrpc"], "2.0", "not JSON-RPC: {line}");
        message
    }

    /// Sends a request and returns its response; notifications on the way are kept.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let message = self.receive();
            if message.get("id") == Some(&json!(id)) {
                return message;
            }
            assert!(
                message.get("method").is_some() && message.get("id").is_none(),
                "an answer to another request: {message}"
            );
            self.notifications.push(message);
        }
    }

    /// `initialize` and `notifications/initialized`; returns the initialize result.
    fn handshake(&mut self) -> Value {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "stdio-test", "version": "1.0"}
            }),
        );
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("initialize failed: {response}"))
            .clone();
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        result
    }

    /// The names of the tools of `tools/list`.
    fn tool_names(&mut self) -> Vec<String> {
        let response = self.request("tools/list", json!({}));
        response["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("tools/list failed: {response}"))
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// `tools/call`; returns the result (a tool error is a result with isError).
    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        response
            .get("result")
            .unwrap_or_else(|| panic!("tools/call {name} failed: {response}"))
            .clone()
    }

    /// Closes standard input and waits for the exit; returns the status and standard error. Any line
    /// still on standard output must be JSON-RPC too.
    fn finish(mut self) -> (ExitStatus, String) {
        drop(self.stdin.take());
        self.wait()
    }

    /// Waits for the exit without closing standard input.
    fn wait(mut self) -> (ExitStatus, String) {
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "ferabido-cove mcp did not exit");
            std::thread::sleep(Duration::from_millis(20));
        };
        while let Ok(line) = self.lines.recv_timeout(Duration::from_millis(200)) {
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("stdout carries a non-JSON line ({e}): {line:?}"));
            assert_eq!(message["jsonrpc"], "2.0", "not JSON-RPC: {line}");
        }
        let stderr = std::mem::replace(&mut self.stderr, std::thread::spawn(String::new));
        (status, stderr.join().unwrap_or_default())
    }
}

/// Runs `f` on the blocking pool, so the server of the harness keeps running on the test's runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f)
        .await
        .expect("the blocking part ran")
}

async fn create_user(ctx: &Ctx, name: &str, admin: bool) {
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.org"),
            is_admin: admin,
            ..CreateUser::default()
        },
    )
    .await
    .expect("create a user");
}

async fn create_token(ctx: &Ctx, user: &str) -> String {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(user.into()),
            name: "stdio-bridge".into(),
            scopes: Scopes::parse("all").expect("scopes"),
            ..CreateToken::default()
        },
    )
    .await
    .expect("create a token");
    created.secret.expose().to_owned()
}

/// The names in the structured result of `list_users`.
fn listed_users(result: &Value) -> Vec<String> {
    assert_ne!(result["isError"], true, "list_users failed: {result}");
    result["structuredContent"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {result}"))
        .iter()
        .map(|user| user["name"].as_str().unwrap().to_owned())
        .collect()
}

/// How a session gets the `users` toolset, which is not on by default.
#[derive(Clone, Copy)]
enum UsersToolset {
    /// The bridge's URL asks for it (`?toolsets=users`).
    InUrl,
    /// A local session has no URL: the client enables it.
    Enable,
}

/// The session every mode must give: the pinned protocol revision, the server's name, the user tools.
fn check_session(mcp: &mut McpProcess, expected_user: &str, users: UsersToolset) {
    let initialized = mcp.handshake();
    assert_eq!(initialized["protocolVersion"], "2025-11-25", "{initialized}");
    assert_eq!(
        initialized["serverInfo"]["name"], "ferabido-cove",
        "{initialized}"
    );
    if let UsersToolset::Enable = users {
        let enabled = mcp.call_tool("enable_toolset", json!({"name": "users"}));
        assert_eq!(enabled["structuredContent"]["changed"], true, "{enabled}");
    }
    let tools = mcp.tool_names();
    assert!(tools.iter().any(|t| t == "list_users"), "{tools:?}");
    assert!(tools.iter().any(|t| t == "get_user"), "{tools:?}");
    let users = listed_users(&mcp.call_tool("list_users", json!({})));
    assert!(users.iter().any(|u| u == expected_user), "{users:?}");
}

fn token_file(dir: &Path, token: &str) -> String {
    let path = dir.join("token");
    std::fs::write(&path, format!("{token}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn mcp_local_serves_an_administrator_session_on_a_stopped_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let data = tmp.path().join("data");
    let data_arg = data.to_str().unwrap();

    // A data directory that does not exist is not created by a typo.
    let (status, stderr) = McpProcess::start(&cwd, &["--data-dir", data_arg, "mcp", "--local"]).finish();
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("does not exist"), "{stderr}");
    assert!(!data.exists());

    std::fs::create_dir(&data).unwrap();
    let created = Command::new(env!("CARGO_BIN_EXE_ferabido-cove"))
        .args(["--data-dir", data_arg, "admin", "user", "create", "alice"])
        .args(["--email", "alice@example.org"])
        .current_dir(&cwd)
        .env_clear()
        .envs(std::env::vars().filter(|(key, _)| key.starts_with("COVE_TEST_POSTGRES")))
        .env("COVE_TEST_POSTGRES_OWNER_PID", std::process::id().to_string())
        .output()
        .expect("run ferabido-cove admin");
    assert!(created.status.success(), "{created:?}");

    let mut mcp = McpProcess::start(&cwd, &["--data-dir", data_arg, "mcp", "--local"]);
    check_session(&mut mcp, "alice", UsersToolset::Enable);
    // The administrator sees the private fields of every user.
    let alice = mcp.call_tool("get_user", json!({"user": "alice"}));
    assert_eq!(
        alice["structuredContent"]["private"]["email"], "alice@example.org",
        "{alice}"
    );
    // The session holds the instance lock: no server can start on the directory meanwhile.
    assert!(matches!(DataDir::open(&data), Err(DataDirError::Locked(_))));

    let (status, stderr) = mcp.finish();
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert_eq!(stderr, "");
    // Closed cleanly: the lock is released.
    DataDir::open(&data).expect("the data directory is free again");
    // Nothing was written outside the data directory.
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_local_goes_through_the_control_socket_of_a_running_instance() {
    let server = TestServer::start().await;
    create_user(server.services(), "bob", false).await;
    let cwd = tempfile::tempdir().unwrap();
    let cwd_path = cwd.path().to_owned();
    let data = server.data_dir().to_str().unwrap().to_owned();

    let (status, stderr) = blocking({
        let (cwd, data) = (cwd_path.clone(), data.clone());
        move || {
            let mut mcp = McpProcess::start(&cwd, &["--data-dir", &data, "mcp", "--local"]);
            check_session(&mut mcp, "bob", UsersToolset::Enable);
            // Administrator tools of the session act as the system: bob's private fields are visible.
            let bob = mcp.call_tool("get_user", json!({"user": "bob"}));
            assert_eq!(
                bob["structuredContent"]["private"]["email"], "bob@example.org",
                "{bob}"
            );
            mcp.finish()
        }
    })
    .await;
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert_eq!(stderr, "");

    // The server's shutdown ends an open session; the command says so and fails.
    let mcp = blocking({
        let (cwd, data) = (cwd_path.clone(), data.clone());
        move || {
            let mut mcp = McpProcess::start(&cwd, &["--data-dir", &data, "mcp", "--local"]);
            mcp.handshake();
            mcp
        }
    })
    .await;
    server.shutdown().await;
    let (status, stderr) = blocking(move || mcp.wait()).await;
    assert_eq!(status.code(), Some(1), "stderr:\n{stderr}");
    assert!(stderr.contains("the instance ended the MCP session"), "{stderr}");
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_bridge_relays_to_the_http_endpoint_with_a_token_file() {
    let server = TestServer::start().await;
    create_user(server.services(), "carol", true).await;
    let token = create_token(server.services(), "carol").await;
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().to_owned();
    let url = server.url("/mcp?toolsets=users");

    let (status, stderr) = blocking({
        let (cwd, url) = (cwd.clone(), url.clone());
        move || {
            let file = token_file(&cwd, &token);
            let mut mcp = McpProcess::start(&cwd, &["mcp", "--url", &url, "--token-file", &file]);
            check_session(&mut mcp, "carol", UsersToolset::InUrl);
            // A request the tool refuses is the server's answer, relayed unchanged.
            let missing = mcp.call_tool("get_user", json!({"user": "nobody"}));
            assert_eq!(missing["isError"], true, "{missing}");
            mcp.finish()
        }
    })
    .await;
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert_eq!(stderr, "");

    // A token the server does not know: the client gets an error answer, stderr says why.
    let (status, stderr) = blocking({
        let (cwd, url) = (cwd.clone(), url.clone());
        move || {
            let file = token_file(&cwd, "cove_not_a_token");
            let mut mcp = McpProcess::start(&cwd, &["mcp", "--url", &url, "--token-file", &file]);
            let response = mcp.request(
                "initialize",
                json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": {"name": "stdio-test", "version": "1.0"}
                }),
            );
            let message = response["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            assert!(message.contains("refused the access token"), "{response}");
            assert!(
                !message.contains("cove_not_a_token"),
                "the token is never echoed: {message}"
            );
            mcp.finish()
        }
    })
    .await;
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.contains("refused the access token (401"), "{stderr}");

    // The token never comes from an argument; a missing token file stops the bridge before it speaks.
    let (status, stderr) = blocking({
        let (cwd, url) = (cwd.clone(), url.clone());
        move || McpProcess::start(&cwd, &["mcp", "--url", &url, "--token-file", "missing"]).finish()
    })
    .await;
    assert_eq!(status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("cannot read the token file"), "{stderr}");
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_bridge_opens_a_new_session_when_the_server_lost_it() {
    // Two servers one after the other on the same data directory and port: the second does not know
    // the sessions of the first (a restart).
    let data = tempfile::tempdir().unwrap();
    let data_dir = data.path().join("data");
    let addr = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let start = || {
        let data_dir = data_dir.clone();
        async move {
            // A child process that another test of this binary forks while the lock file is open holds
            // the lock until it executes: try again for a moment.
            for _ in 0..50 {
                let data_dir = data_dir.clone();
                match TestServer::builder()
                    .settings(move |s| {
                        s.data_dir = data_dir;
                        s.http.listen = addr;
                    })
                    .try_start()
                    .await
                {
                    Ok(server) => return server,
                    Err(StartError::DataDir(DataDirError::Locked(_))) => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(e) => panic!("cannot start the test server: {e}"),
                }
            }
            panic!("the data directory stayed locked");
        }
    };
    let first = start().await;
    create_user(first.services(), "dave", true).await;
    let token = create_token(first.services(), "dave").await;
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().to_owned();
    let url = first.url("/mcp?toolsets=users");

    let mcp = blocking(move || {
        let file = token_file(&cwd, &token);
        let mut mcp = McpProcess::start(&cwd, &["mcp", "--url", &url, "--token-file", &file]);
        check_session(&mut mcp, "dave", UsersToolset::InUrl);
        mcp
    })
    .await;
    first.shutdown().await;
    let second = start().await;

    let (status, stderr) = blocking(move || {
        let mut mcp = mcp;
        // The old session is unknown now: the bridge opens a new one, sends the call again and tells
        // the client that the tool list may have changed.
        let users = listed_users(&mcp.call_tool("list_users", json!({})));
        assert!(users.iter().any(|u| u == "dave"), "{users:?}");
        assert!(
            mcp.notifications
                .iter()
                .any(|n| n["method"] == "notifications/tools/list_changed"),
            "{:?}",
            mcp.notifications
        );
        mcp.finish()
    })
    .await;
    assert_eq!(status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.contains("the MCP session had expired"), "{stderr}");
    second.shutdown().await;
}

#[test]
fn mcp_needs_exactly_one_mode() {
    let tmp = tempfile::tempdir().unwrap();
    for args in [
        &["mcp"][..],
        &["mcp", "--local", "--url", "http://127.0.0.1:1/mcp"],
        &["mcp", "--local", "--token-file", "token"],
    ] {
        let (status, stderr) = McpProcess::start(tmp.path(), args).finish();
        assert_eq!(status.code(), Some(2), "{args:?}: {stderr}");
    }
}
