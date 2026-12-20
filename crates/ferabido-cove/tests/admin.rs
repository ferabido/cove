//! Tests of `ferabido-cove admin ...` (E14.1): the binary against a stopped instance (it opens the data
//! directory itself) and against a running one (a server of the harness, reached through its control
//! socket). The results are checked through the services.
//!
//! The binary runs in an empty working directory with a cleared environment (only `PATH`), so neither a
//! `config.toml` nor `COVE_*` variables of the machine can reach it.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use cove_core::users::{self, Credentials, Password};
use cove_core::{Actor, Error, tokens};
use cove_test::TestServer;
use ferabido_cove::control;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// One run of the binary.
struct Run {
    output: Output,
}

impl Run {
    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.output.stdout).into_owned()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }

    #[track_caller]
    fn success(self) -> Self {
        assert!(
            self.output.status.success(),
            "exit {:?}\nstdout:\n{}\nstderr:\n{}",
            self.output.status.code(),
            self.stdout(),
            self.stderr()
        );
        self
    }

    /// Asserts exit code 1 and returns stderr.
    #[track_caller]
    fn failure(self) -> String {
        assert_eq!(
            self.output.status.code(),
            Some(1),
            "stdout:\n{}\nstderr:\n{}",
            self.stdout(),
            self.stderr()
        );
        self.stderr()
    }

    #[track_caller]
    fn json(&self) -> Value {
        serde_json::from_slice(&self.output.stdout)
            .unwrap_or_else(|e| panic!("not JSON ({e}):\n{}", self.stdout()))
    }

    /// The value after `prefix` on a line of stdout.
    #[track_caller]
    fn line_value(&self, prefix: &str) -> String {
        let stdout = self.stdout();
        stdout
            .lines()
            .find_map(|line| line.strip_prefix(prefix))
            .unwrap_or_else(|| panic!("no line {prefix:?} in:\n{stdout}"))
            .to_owned()
    }
}

/// Runs `ferabido-cove --data-dir <data> admin <args>` with `stdin`.
fn admin(cwd: &Path, data: &Path, args: &[&str], stdin: Option<&str>) -> Run {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferabido-cove"));
    cmd.arg("--data-dir")
        .arg(data)
        .arg("admin")
        .args(args)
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
    let mut pipe = child.stdin.take().expect("piped stdin");
    if let Some(text) = stdin {
        pipe.write_all(text.as_bytes()).expect("write stdin");
    }
    drop(pipe);
    Run {
        output: child.wait_with_output().expect("wait for ferabido-cove"),
    }
}

/// [`admin`] on the blocking pool, so the server of the harness keeps running on this test's runtime.
async fn admin_async(cwd: &Path, data: &Path, args: &[&str], stdin: Option<&str>) -> Run {
    let (cwd, data) = (cwd.to_owned(), data.to_owned());
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let stdin = stdin.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        admin(&cwd, &data, &args, stdin.as_deref())
    })
    .await
    .expect("the admin command ran")
}

async fn sign_in(server: &TestServer, login: &str, password: &str) -> Result<Actor, Error> {
    let credentials = Credentials {
        login: login.into(),
        password: Password::new(password),
    };
    users::authenticate(server.services(), &Actor::Anonymous, credentials)
        .await
        .map(|signed_in| signed_in.actor)
}

fn names(list: &Value) -> Vec<String> {
    list["users"]
        .as_array()
        .expect("a list of users")
        .iter()
        .map(|u| u["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn admin_commands_work_on_a_stopped_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let data = tmp.path().join("data");

    // A data directory that does not exist is not created by a typo.
    let stderr = admin(&cwd, &data, &["user", "list"], None).failure();
    assert!(stderr.contains("does not exist"), "{stderr}");
    assert!(!data.exists());
    std::fs::create_dir(&data).unwrap();

    // A generated password, shown once.
    let alice = admin(
        &cwd,
        &data,
        &[
            "user",
            "create",
            "alice",
            "--email",
            "alice@example.com",
            "--admin",
        ],
        None,
    )
    .success();
    assert!(
        alice.stdout().starts_with("user alice created (administrator)\n"),
        "{}",
        alice.stdout()
    );
    let alice_password = alice.line_value("password (shown once): ");
    assert_eq!(alice_password.len(), 24);

    // A password from standard input.
    let bob = admin(
        &cwd,
        &data,
        &[
            "user",
            "create",
            "bob",
            "--email",
            "bob@example.com",
            "--password-stdin",
        ],
        Some("correct horse battery\n"),
    )
    .success();
    assert_eq!(bob.stdout(), "user bob created\n");

    // Errors are English sentences from the codes.
    let stderr = admin(
        &cwd,
        &data,
        &["user", "create", "BOB", "--email", "b2@example.com"],
        None,
    )
    .failure();
    assert_eq!(stderr, "error: the name BOB is taken\n");
    let stderr = admin(
        &cwd,
        &data,
        &["user", "create", "ca rol", "--email", "nope", "--password-stdin"],
        Some("short"),
    )
    .failure();
    assert!(stderr.contains("error: the name may contain only"), "{stderr}");
    assert!(
        stderr.contains("error: the e-mail address is not valid"),
        "{stderr}"
    );
    assert!(stderr.contains("error: the password is too short"), "{stderr}");
    let stderr = admin(&cwd, &data, &["user", "disable", "nobody"], None).failure();
    assert_eq!(stderr, "error: user nobody does not exist\n");

    let list = admin(&cwd, &data, &["user", "list", "--json"], None)
        .success()
        .json();
    assert_eq!(names(&list), ["alice", "bob"]);
    assert_eq!(list["users"][0]["is_admin"], true);
    assert_eq!(list["users"][1]["is_admin"], false);
    let table = admin(&cwd, &data, &["user", "list"], None).success().stdout();
    assert!(table.starts_with("ID  NAME   EMAIL"), "{table}");

    // The last administrator stays.
    let stderr = admin(&cwd, &data, &["user", "set-admin", "alice", "--revoke"], None).failure();
    assert_eq!(
        stderr,
        "error: this would leave the instance without an active administrator\n"
    );
    let promoted = admin(&cwd, &data, &["user", "set-admin", "bob"], None).success();
    assert_eq!(promoted.stdout(), "bob is an administrator\n");
    admin(&cwd, &data, &["user", "disable", "alice"], None).success();

    // A password from a file.
    let file = tmp.path().join("new-password");
    std::fs::write(&file, "a new long passphrase\n").unwrap();
    let reset = admin(
        &cwd,
        &data,
        &[
            "user",
            "reset-password",
            "bob",
            "--password-file",
            file.to_str().unwrap(),
        ],
        None,
    )
    .success();
    assert_eq!(reset.stdout(), "password of bob set\n");

    // Tokens: the value once, then only the prefix.
    let created = admin(
        &cwd,
        &data,
        &[
            "token", "create", "bob", "--name", "ci", "--scopes", "all", "--json",
        ],
        None,
    )
    .success()
    .json();
    let secret = created["secret"].as_str().unwrap().to_owned();
    assert!(secret.starts_with("cove_"), "{created}");
    let listed = admin(&cwd, &data, &["token", "list", "bob"], None)
        .success()
        .stdout();
    assert!(listed.contains(" ci "), "{listed}");
    assert!(!listed.contains(&secret), "{listed}");
    let stderr = admin(
        &cwd,
        &data,
        &["token", "create", "bob", "--name", "CI", "--scopes", "read:user"],
        None,
    )
    .failure();
    assert_eq!(
        stderr,
        "error: user bob has an access token named \"CI\" already\n"
    );

    // The changes are in the instance: start a server on the same data directory.
    let server = TestServer::builder()
        .settings(|s| s.data_dir = data.clone())
        .start()
        .await;
    let bob = sign_in(&server, "bob", "a new long passphrase").await.unwrap();
    assert!(matches!(&bob, Actor::User(user) if user.is_admin()), "{bob:?}");
    assert_eq!(
        sign_in(&server, "alice", &alice_password).await,
        Err(Error::Forbidden),
        "alice is disabled"
    );
    let token = tokens::authenticate_token(server.services(), &secret)
        .await
        .unwrap();
    assert_eq!(token.user_id(), bob.user_id());
    server.shutdown().await;

    let id = created["token"]["id"].to_string();
    let revoked = admin(&cwd, &data, &["token", "revoke", &id], None).success();
    assert_eq!(revoked.stdout(), format!("access token {id} revoked\n"));
    let stderr = admin(&cwd, &data, &["token", "revoke", &id], None).failure();
    assert_eq!(stderr, format!("error: access token {id} does not exist\n"));

    // Nothing was written outside the data directory.
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);
}

#[tokio::test]
async fn admin_commands_reach_a_running_instance_through_the_control_socket() {
    let server = TestServer::start().await;
    let data = server.data_dir().to_owned();
    let cwd = server.root().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let socket = control::socket_path(&data);
    let mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let created = admin_async(
        &cwd,
        &data,
        &[
            "user",
            "create",
            "carol",
            "--email",
            "carol@example.com",
            "--admin",
            "--password-stdin",
        ],
        Some("carol's long passphrase"),
    )
    .await
    .success();
    assert!(
        created
            .stdout()
            .starts_with("user carol created (administrator)\n")
    );
    let carol = sign_in(&server, "carol", "carol's long passphrase")
        .await
        .unwrap();

    // The same messages as on a stopped instance.
    let stderr = admin_async(
        &cwd,
        &data,
        &["user", "create", "carol", "--email", "c@example.com"],
        None,
    )
    .await
    .failure();
    assert_eq!(stderr, "error: the name carol is taken\n");
    let stderr = admin_async(&cwd, &data, &["user", "disable", "carol"], None)
        .await
        .failure();
    assert_eq!(
        stderr,
        "error: this would leave the instance without an active administrator\n"
    );

    for name in ["dave", "erin", "frank"] {
        let email = format!("{name}@example.com");
        admin_async(&cwd, &data, &["user", "create", name, "--email", &email], None)
            .await
            .success();
    }
    let all = admin_async(
        &cwd,
        &data,
        &["user", "list", "--all", "--limit", "2", "--json"],
        None,
    )
    .await
    .success()
    .json();
    assert_eq!(names(&all), ["carol", "dave", "erin", "frank"]);
    assert_eq!(all.get("next_cursor"), None);
    let first = admin_async(&cwd, &data, &["user", "list", "--limit", "2"], None)
        .await
        .success()
        .stdout();
    assert!(first.contains("more: --cursor "), "{first}");

    let reset = admin_async(&cwd, &data, &["user", "reset-password", "dave"], None)
        .await
        .success();
    let dave_password = reset.line_value("password (shown once): ");
    sign_in(&server, "dave", &dave_password).await.unwrap();
    admin_async(&cwd, &data, &["user", "disable", "dave"], None)
        .await
        .success();
    assert_eq!(
        sign_in(&server, "dave", &dave_password).await,
        Err(Error::Forbidden)
    );
    admin_async(&cwd, &data, &["user", "enable", "dave"], None)
        .await
        .success();
    sign_in(&server, "dave", &dave_password).await.unwrap();

    // A token through the socket works against the services and stops working when revoked.
    let created = admin_async(
        &cwd,
        &data,
        &[
            "token",
            "create",
            "carol",
            "--name",
            "agent",
            "--scopes",
            "read:user",
            "--read-only",
            "--json",
        ],
        None,
    )
    .await
    .success()
    .json();
    let secret = created["secret"].as_str().unwrap().to_owned();
    let actor = tokens::authenticate_token(server.services(), &secret)
        .await
        .unwrap();
    assert_eq!(actor.user_id(), carol.user_id());
    let id = created["token"]["id"].to_string();
    admin_async(&cwd, &data, &["token", "revoke", &id], None)
        .await
        .success();
    assert_eq!(
        tokens::authenticate_token(server.services(), &secret).await,
        Err(Error::Unauthenticated)
    );

    server.shutdown().await;
    assert!(!socket.exists(), "the socket is removed at shutdown");
}

/// Sends request lines over a raw connection and returns the answer lines.
async fn exchange(socket: &Path, lines: &[&str]) -> Vec<Value> {
    let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut answers = Vec::new();
    for line in lines {
        write.write_all(line.as_bytes()).await.unwrap();
        write.write_all(b"\n").await.unwrap();
        let mut answer = String::new();
        reader.read_line(&mut answer).await.unwrap();
        answers.push(serde_json::from_str(&answer).unwrap());
    }
    answers
}

#[tokio::test]
async fn admin_mail_test_queues_a_message_the_running_server_delivers() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("mails");
    let server = TestServer::builder()
        .settings({
            let out = out.clone();
            move |s| {
                s.mail.enabled = true;
                s.mail.transport = cove_test::MailTransport::Log;
                s.mail.log_dir = Some(out);
                s.jobs.poll_interval_ms = 50;
            }
        })
        .start()
        .await;
    let data = server.data_dir().to_owned();
    let cwd = server.root().join("cwd");
    std::fs::create_dir(&cwd).unwrap();

    let bad = admin_async(&cwd, &data, &["mail", "test", "nobody"], None)
        .await
        .failure();
    assert!(bad.contains("e-mail address"), "{bad}");
    let done = admin_async(&cwd, &data, &["mail", "test", "root@example.org"], None)
        .await
        .success();
    assert!(
        done.stdout()
            .starts_with("test message to root@example.org queued")
    );
    for _ in 0..100 {
        if std::fs::read_dir(&out).is_ok_and(|mut d| d.next().is_some()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(std::fs::read_dir(&out).unwrap().next().is_some());
    let json = admin_async(&cwd, &data, &["--json", "mail", "test", "root@example.org"], None)
        .await
        .success()
        .json();
    assert_eq!(json["queued"], "root@example.org");
    server.shutdown().await;

    // Without mail.enabled the command says why.
    let tmp = tempfile::tempdir().unwrap();
    let server = TestServer::start().await;
    let cwd = tmp.path();
    let off = admin_async(
        cwd,
        server.data_dir(),
        &["mail", "test", "root@example.org"],
        None,
    )
    .await
    .failure();
    assert!(off.contains("mail.enabled"), "{off}");
    server.shutdown().await;
}

#[tokio::test]
async fn control_protocol_is_versioned_and_refuses_what_it_does_not_know() {
    let server = TestServer::start().await;
    let socket = control::socket_path(server.data_dir());
    let answers = exchange(
        &socket,
        &[
            r#"{"v":2,"op":"user_list"}"#,
            r#"{"v":1,"op":"repo_delete","repo":"x"}"#,
            "not json",
            r#"{"v":1,"op":"user_create","name":"gina"}"#,
            r#"{"v":1,"op":"user_list","limit":1}"#,
        ],
    )
    .await;
    assert_eq!(answers[0]["v"], 1);
    assert_eq!(answers[0]["error"]["code"], "unsupported_version");
    assert_eq!(answers[1]["error"]["code"], "bad_request");
    assert_eq!(answers[2]["error"]["code"], "bad_request");
    assert_eq!(answers[3]["error"]["code"], "bad_request", "missing e-mail");
    // The connection stays usable after refused requests.
    assert_eq!(answers[4]["ok"]["kind"], "users");
    assert_eq!(answers[4]["ok"]["users"], Value::Array(Vec::new()));

    let answers = exchange(
        &socket,
        &[r#"{"v":1,"op":"user_create","name":"gina","email":"gina@example.com","password":"gina's long passphrase"}"#],
    )
    .await;
    assert_eq!(answers[0]["ok"]["kind"], "user_created");
    assert_eq!(answers[0]["ok"]["user"]["name"], "gina");
    assert!(answers[0]["ok"]["user"].get("password").is_none());
    assert!(
        answers[0]["ok"].get("token").is_none(),
        "no administrator, no token"
    );
    sign_in(&server, "gina", "gina's long passphrase").await.unwrap();

    // A line over the limit is refused and the connection closed.
    let long = format!(
        r#"{{"v":1,"op":"user_list","prefix":"{}"}}"#,
        "x".repeat(control::MAX_REQUEST_BYTES)
    );
    let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let (read, mut write) = stream.into_split();
    write.write_all(long.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(read);
    let mut answer = String::new();
    reader.read_line(&mut answer).await.unwrap();
    let answer: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer["error"]["code"], "bad_request");
    let mut rest = String::new();
    assert_eq!(reader.read_line(&mut rest).await.unwrap(), 0, "closed");

    server.shutdown().await;
}

#[tokio::test]
async fn a_stale_control_socket_is_replaced_at_start() {
    let tmp = tempfile::tempdir().unwrap();
    let data: PathBuf = tmp.path().join("data");
    // A data directory of an earlier run, made by hand: opening it here would take the instance lock in
    // this process, and a child process that another test forks at that moment keeps the lock until it
    // execs, so the server below could find it still held.
    std::fs::create_dir(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(data.join("VERSION"), "1\n").unwrap();
    // A crashed server leaves its socket file behind.
    let socket = control::socket_path(&data);
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    assert!(socket.exists());

    let server = TestServer::builder()
        .settings(|s| s.data_dir = data.clone())
        .start()
        .await;
    let answers = exchange(&socket, &[r#"{"v":1,"op":"user_list"}"#]).await;
    assert_eq!(answers[0]["ok"]["kind"], "users");
    server.shutdown().await;
    assert!(!socket.exists());
}

// -------------------------------------------------------------------------------------------------------
// The first administrator (E04.3)

#[tokio::test]
async fn bootstrap_from_an_empty_data_directory_to_an_authenticated_service_call() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir(&data).unwrap();

    let created = admin(
        &cwd,
        &data,
        &["user", "create", "--admin", "--email", "root@example.com", "root"],
        None,
    )
    .success();
    let lines: Vec<String> = created.stdout().lines().map(str::to_owned).collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0], "user root created (administrator)");
    assert!(lines[1].starts_with("password (shown once): "), "{lines:?}");
    let token = created.line_value("access token (shown once): ");
    assert!(token.starts_with("cove_"), "{token}");

    // More administrators are fine, but only the first gets a token.
    let second = admin(
        &cwd,
        &data,
        &[
            "user",
            "create",
            "--admin",
            "--email",
            "second@example.com",
            "second",
        ],
        None,
    )
    .success();
    assert!(!second.stdout().contains("access token"), "{}", second.stdout());

    let server = TestServer::builder()
        .settings(|s| s.data_dir = data.clone())
        .start()
        .await;
    let actor = tokens::authenticate_token(server.services(), &token)
        .await
        .unwrap();
    let list = users::list_users(
        server.services(),
        &actor,
        users::UserQuery::default(),
        cove_core::PageRequest::first(),
    )
    .await
    .unwrap();
    let names: Vec<&str> = list.items.iter().map(|u| u.name.as_str()).collect();
    assert_eq!(names, ["root", "second"]);
    assert!(
        list.items[0].private.is_some(),
        "the bootstrap token acts as the administrator"
    );

    // A second bootstrap is refused.
    let again = users::bootstrap_admin(
        server.services(),
        &Actor::System,
        users::CreateUser {
            name: "third".into(),
            email: "third@example.com".into(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        again.unwrap_err(),
        Error::conflict(cove_core::codes::ADMIN_EXISTS)
    );
    server.shutdown().await;
}

#[tokio::test]
async fn bootstrap_through_the_control_socket_of_a_running_instance() {
    let server = TestServer::start().await;
    let data = server.data_dir().to_owned();
    let cwd = server.root().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let created = admin_async(
        &cwd,
        &data,
        &[
            "user",
            "create",
            "--admin",
            "--email",
            "root@example.com",
            "root",
            "--json",
        ],
        None,
    )
    .await
    .success()
    .json();
    assert_eq!(created["user"]["is_admin"], true);
    assert_eq!(created["token"]["token"]["name"], "bootstrap");
    assert_eq!(created["token"]["token"]["scopes"], "all");
    let secret = created["token"]["secret"].as_str().unwrap();
    let actor = tokens::authenticate_token(server.services(), secret)
        .await
        .unwrap();
    users::get_user(server.services(), &actor, "root".into())
        .await
        .unwrap();
    server.shutdown().await;
}

/// Settings for the bootstrap from files below `dir`.
fn bootstrap_settings(dir: &Path, name: &str) -> ferabido_cove::config::BootstrapSettings {
    let password = dir.join("admin-password");
    std::fs::write(&password, "a container passphrase\n").unwrap();
    ferabido_cove::config::BootstrapSettings {
        admin_name: Some(name.into()),
        admin_email: Some(format!("{name}@example.com")),
        admin_password_file: Some(password),
        token_file: Some(dir.join("token")),
    }
}

#[tokio::test]
async fn bootstrap_settings_create_the_administrator_at_start_once() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let bootstrap = bootstrap_settings(tmp.path(), "admin");
    let token_file = tmp.path().join("token");

    let server = TestServer::builder()
        .settings(|s| {
            s.data_dir = data.clone();
            s.bootstrap = bootstrap.clone();
        })
        .start()
        .await;
    let mode = std::fs::metadata(&token_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let token = std::fs::read_to_string(&token_file).unwrap();
    let token = token.trim_end();
    let actor = tokens::authenticate_token(server.services(), token)
        .await
        .unwrap();
    let me = users::get_user(server.services(), &actor, "admin".into())
        .await
        .unwrap();
    assert!(me.private.unwrap().is_admin);
    sign_in(&server, "admin", "a container passphrase").await.unwrap();
    server.shutdown().await;

    // The next start ignores the settings: the token file and the users stay as they are.
    let server = TestServer::builder()
        .settings(|s| {
            s.data_dir = data.clone();
            s.bootstrap = bootstrap_settings(tmp.path(), "other");
        })
        .start()
        .await;
    assert_eq!(std::fs::read_to_string(&token_file).unwrap().trim_end(), token);
    assert_eq!(
        users::get_user(server.services(), &Actor::System, "other".into()).await,
        Err(Error::NotFound)
    );
    tokens::authenticate_token(server.services(), token)
        .await
        .unwrap();
    server.shutdown().await;
}

#[tokio::test]
async fn bootstrap_settings_that_cannot_work_stop_the_start() {
    let tmp = tempfile::tempdir().unwrap();
    let mut bootstrap = bootstrap_settings(tmp.path(), "admin");
    bootstrap.token_file = None;
    let error = TestServer::builder()
        .settings(|s| s.bootstrap = bootstrap.clone())
        .try_start()
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("bootstrap.token_file is not"),
        "{error}"
    );

    let mut bootstrap = bootstrap_settings(tmp.path(), "admin");
    bootstrap.admin_email = Some("not an address".into());
    let error = TestServer::builder()
        .settings(|s| s.bootstrap = bootstrap)
        .try_start()
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot create the administrator from the bootstrap settings: the e-mail address is not valid"
    );
    assert!(!tmp.path().join("token").exists(), "no token file is left");
}

#[tokio::test]
async fn admin_auth_adds_tests_disables_orders_and_removes_sources() {
    use cove_test::oidc_provider::{Algorithm, TestOidcProvider};
    let server = TestServer::start().await;
    let provider = TestOidcProvider::start(Algorithm::Es256).await;
    let data = server.data_dir().to_owned();
    let cwd = server.root().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let issuer = provider.issuer();
    let secret = provider.client_secret();

    let empty = admin_async(&cwd, &data, &["auth", "list"], None).await.success();
    assert!(
        empty.stdout().contains("no authentication sources"),
        "{}",
        empty.stdout()
    );

    // The secret comes on standard input and is never printed.
    let added = admin_async(
        &cwd,
        &data,
        &[
            "--json",
            "auth",
            "add",
            "oidc",
            "--name",
            "Company",
            "--provider",
            "generic",
            "--issuer-url",
            &issuer,
            "--client-id",
            provider.client_id(),
            "--client-secret-stdin",
            "--group-map",
            "devs=acme/developers",
            "--sync-avatar",
        ],
        Some(&format!("{secret}\n")),
    )
    .await
    .success();
    assert!(!added.stdout().contains(secret), "{}", added.stdout());
    let json = added.json();
    let id = json["source"]["id"].as_i64().unwrap();
    assert_eq!(json["source"]["name"], "Company");
    assert_eq!(json["source"]["enabled"], true);
    assert_eq!(json["source"]["config"]["client_secret_set"], true);
    assert_eq!(
        json["source"]["config"]["group_mappings"][0]["team"],
        "developers"
    );
    assert!(
        json["source"]["callback_url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/user/oauth2/{id}/callback"))
    );
    let id = id.to_string();

    // The same name again, and bad settings.
    let again = admin_async(
        &cwd,
        &data,
        &[
            "auth",
            "add",
            "oidc",
            "--name",
            "company",
            "--issuer-url",
            &issuer,
            "--client-id",
            "x",
        ],
        None,
    )
    .await
    .failure();
    assert!(again.contains("exists already"), "{again}");
    let bad = admin_async(
        &cwd,
        &data,
        &["auth", "add", "oidc", "--name", "Bad", "--client-id", "x"],
        None,
    )
    .await
    .failure();
    assert!(bad.contains("issuer URL"), "{bad}");

    // A secret file works as well as stdin; a two-line one is refused.
    let file = cwd.join("secret");
    std::fs::write(&file, "one\ntwo\n").unwrap();
    let file_arg = file.to_str().unwrap();
    let two = admin_async(
        &cwd,
        &data,
        &[
            "auth",
            "add",
            "oidc",
            "--name",
            "Two",
            "--issuer-url",
            &issuer,
            "--client-id",
            "x",
            "--client-secret-file",
            file_arg,
        ],
        None,
    )
    .await
    .failure();
    assert!(two.contains("one line"), "{two}");

    let tested = admin_async(&cwd, &data, &["auth", "test", &id], None)
        .await
        .success();
    assert!(
        tested.stdout().contains("the connection works"),
        "{}",
        tested.stdout()
    );
    let shown = admin_async(&cwd, &data, &["auth", "show", &id], None)
        .await
        .success();
    assert!(shown.stdout().contains("redirect URL"), "{}", shown.stdout());
    assert!(shown.stdout().contains("last test ok"), "{}", shown.stdout());

    let disabled = admin_async(&cwd, &data, &["auth", "disable", &id], None)
        .await
        .success();
    assert!(disabled.stdout().contains("disabled"));
    assert!(
        cove_core::auth_sources::list_sign_in_sources(server.services())
            .await
            .unwrap()
            .is_empty()
    );
    admin_async(&cwd, &data, &["auth", "enable", &id], None)
        .await
        .success();
    assert_eq!(
        cove_core::auth_sources::list_sign_in_sources(server.services())
            .await
            .unwrap()
            .len(),
        1
    );

    admin_async(
        &cwd,
        &data,
        &["auth", "set", &id, "--name", "Renamed", "--admin-group", "ops"],
        None,
    )
    .await
    .success();
    let list = admin_async(&cwd, &data, &["--json", "auth", "list"], None)
        .await
        .success()
        .json();
    assert_eq!(list["sources"][0]["name"], "Renamed");
    assert_eq!(list["sources"][0]["config"]["admin_group"], "ops");

    // Local passwords: refused while no source is enabled, allowed with one.
    admin_async(&cwd, &data, &["auth", "disable", &id], None)
        .await
        .success();
    let refused = admin_async(&cwd, &data, &["auth", "local-passwords", "off"], None)
        .await
        .failure();
    assert!(refused.contains("local passwords"), "{refused}");
    admin_async(&cwd, &data, &["auth", "enable", &id], None)
        .await
        .success();
    let off = admin_async(&cwd, &data, &["auth", "local-passwords", "off"], None)
        .await
        .success();
    assert!(off.stdout().contains("local passwords are off"));
    assert!(cove_core::auth_sources::local_passwords_disabled(
        server.services()
    ));
    let stuck = admin_async(&cwd, &data, &["auth", "disable", &id], None)
        .await
        .failure();
    assert!(stuck.contains("no enabled authentication source"), "{stuck}");
    admin_async(&cwd, &data, &["auth", "local-passwords", "on"], None)
        .await
        .success();

    let removed = admin_async(&cwd, &data, &["auth", "remove", &id], None)
        .await
        .success();
    assert!(removed.stdout().contains("deleted"));
    let gone = admin_async(&cwd, &data, &["auth", "show", &id], None)
        .await
        .failure();
    assert!(gone.contains("does not exist"), "{gone}");
    server.shutdown().await;
}

#[tokio::test]
async fn admin_auth_works_on_a_stopped_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir(&data).unwrap();
    let added = admin(
        &cwd,
        &data,
        &[
            "auth",
            "add",
            "oidc",
            "--name",
            "GitHub",
            "--provider",
            "github",
            "--client-id",
            "abc",
            "--client-secret-stdin",
            "--disabled",
        ],
        Some("shh\n"),
    )
    .success();
    assert!(added.stdout().contains("added"), "{}", added.stdout());
    assert!(!added.stdout().contains("shh"));
    let list = admin(&cwd, &data, &["auth", "list"], None).success();
    assert!(
        list.stdout().contains("GitHub") && list.stdout().contains("github"),
        "{}",
        list.stdout()
    );
    // A test needs no running server either: GitHub is unreachable here, so only the shape is checked.
}

#[tokio::test]
async fn admin_auth_adds_ldap_and_smtp_sources_and_synchronises() {
    use cove_test::ldap_server::{LdapOptions, TestLdapServer};
    use cove_test::smtp::{SinkOptions, SmtpSink};
    let server = TestServer::start().await;
    let ldap = TestLdapServer::start(LdapOptions::default()).await;
    ldap.add(
        "cn=svc,dc=example,dc=org",
        &[("cn", &["svc"])],
        Some("svc-secret"),
    );
    ldap.add(
        "uid=ann,ou=people,dc=example,dc=org",
        &[
            ("objectClass", &["inetOrgPerson"]),
            ("uid", &["ann"]),
            ("mail", &["ann@example.org"]),
        ],
        Some("ann-secret"),
    );
    let sink = SmtpSink::start(SinkOptions::default()).await;
    let data = server.data_dir().to_owned();
    let cwd = server.root().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let port = ldap.port().to_string();

    let added = admin_async(
        &cwd,
        &data,
        &[
            "--json",
            "auth",
            "add",
            "ldap",
            "--name",
            "Directory",
            "--host",
            "127.0.0.1",
            "--port",
            &port,
            "--security",
            "none",
            "--bind-dn",
            "cn=svc,dc=example,dc=org",
            "--bind-password-stdin",
            "--user-base",
            "ou=people,dc=example,dc=org",
            "--sync",
        ],
        Some("svc-secret\n"),
    )
    .await
    .success();
    assert!(!added.stdout().contains("svc-secret"), "{}", added.stdout());
    let json = added.json();
    assert_eq!(json["source"]["kind"], "ldap");
    assert_eq!(json["source"]["config"]["bind_password_set"], true);
    let id = json["source"]["id"].as_i64().unwrap().to_string();

    let tested = admin_async(&cwd, &data, &["auth", "test", &id], None)
        .await
        .success();
    assert!(
        tested.stdout().contains("the connection works"),
        "{}",
        tested.stdout()
    );
    let synced = admin_async(&cwd, &data, &["auth", "sync", &id], None)
        .await
        .success();
    assert!(synced.stdout().contains("synchronised"), "{}", synced.stdout());
    admin_async(
        &cwd,
        &data,
        &["auth", "set-ldap", &id, "--timeout-secs", "7", "--keep-missing"],
        None,
    )
    .await
    .success();
    let shown = admin_async(&cwd, &data, &["auth", "show", &id], None)
        .await
        .success();
    assert!(
        shown.stdout().contains("last synchronisation ok"),
        "{}",
        shown.stdout()
    );
    assert!(shown.stdout().contains("timeout_secs: 7"), "{}", shown.stdout());

    let sink_port = sink.port().to_string();
    let smtp = admin_async(
        &cwd,
        &data,
        &[
            "auth",
            "add",
            "smtp",
            "--name",
            "Mailbox",
            "--host",
            "127.0.0.1",
            "--port",
            &sink_port,
            "--security",
            "none",
            "--allow-domain",
            "example.org",
        ],
        None,
    )
    .await
    .success();
    assert!(smtp.stdout().contains("added"), "{}", smtp.stdout());
    let no_domain = admin_async(
        &cwd,
        &data,
        &["auth", "add", "smtp", "--name", "Empty", "--host", "127.0.0.1"],
        None,
    )
    .await
    .failure();
    assert!(
        no_domain.contains("allowed_domains") || no_domain.contains("invalid"),
        "{no_domain}"
    );
    let list = admin_async(&cwd, &data, &["auth", "list"], None).await.success();
    assert!(
        list.stdout().contains("ldap") && list.stdout().contains("smtp"),
        "{}",
        list.stdout()
    );
}
