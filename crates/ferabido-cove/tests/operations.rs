//! Operations of M09: built-in HTTPS (E14.6), `/readyz` and `/metrics` (E14.7), the command line of
//! backup, restore and doctor (E14.4, E14.5).

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use cove_test::TestServer;

const CERT: &str = include_str!("data/tls_cert.pem");
const KEY: &str = include_str!("data/tls_key.pem");
// A second pair, for the renewal.
const CERT2: &str = include_str!("../../cove-test/src/ldap_test_cert.pem");
const KEY2: &str = include_str!("../../cove-test/src/ldap_test_key.pem");

fn der_of(pem: &str) -> Vec<u8> {
    use tokio_rustls::rustls::pki_types::{CertificateDer, pem::PemObject};
    CertificateDer::from_pem_slice(pem.as_bytes())
        .unwrap()
        .as_ref()
        .to_vec()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .tls_info(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn tls_server(dir: &Path, redirect: Option<u16>) -> TestServer {
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    std::fs::write(&cert, CERT).unwrap();
    std::fs::write(&key, KEY).unwrap();
    TestServer::builder()
        .settings(move |s| {
            s.http.tls_cert_file = Some(cert);
            s.http.tls_key_file = Some(key);
            s.http.tls_reload_secs = 1;
            s.http.redirect_listen = redirect.map(|p| format!("127.0.0.1:{p}").parse().unwrap());
        })
        .start()
        .await
}

#[tokio::test]
async fn https_serves_http2_and_follows_a_renewed_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let server = tls_server(dir.path(), None).await;
    let url = format!("https://127.0.0.1:{}/healthz", server.addr().port());
    let client = client();

    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.version(), reqwest::Version::HTTP_2, "ALPN offers h2");
    let served = response
        .extensions()
        .get::<reqwest::tls::TlsInfo>()
        .and_then(|info| info.peer_certificate().map(<[u8]>::to_vec))
        .expect("the certificate of the peer");
    assert_eq!(served, der_of(CERT));
    assert_eq!(server.instance().http_url(), format!("https://{}", server.addr()));

    // Plain HTTP on the TLS port is not served.
    let plain = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/healthz", server.addr().port()))
        .timeout(Duration::from_secs(5))
        .send()
        .await;
    assert!(plain.is_err(), "no cleartext on the HTTPS port");

    // Renewal: the files change, new connections see the new certificate within seconds.
    std::fs::write(dir.path().join("cert.pem"), CERT2).unwrap();
    std::fs::write(dir.path().join("key.pem"), KEY2).unwrap();
    let wanted = der_of(CERT2);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        // A new client: no connection is reused.
        let response = self::client().get(&url).send().await.unwrap();
        let served = response
            .extensions()
            .get::<reqwest::tls::TlsInfo>()
            .and_then(|info| info.peer_certificate().map(<[u8]>::to_vec))
            .unwrap();
        if served == wanted {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the renewed certificate was not picked up"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    // A pair that does not load keeps the old certificate in use and the server running.
    std::fs::write(dir.path().join("cert.pem"), "garbage").unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let response = self::client().get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    server.shutdown().await;
}

#[tokio::test]
async fn the_plain_listener_redirects_to_https() {
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let server = tls_server(dir.path(), Some(port)).await;
    let response = client()
        .get(format!(
            "http://127.0.0.1:{port}/owner/repo.git/info/refs?service=git-upload-pack"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 308);
    assert_eq!(
        response.headers()["location"],
        format!(
            "https://127.0.0.1:{}/owner/repo.git/info/refs?service=git-upload-pack",
            server.addr().port()
        )
        .as_str()
    );
    server.shutdown().await;
}

#[test]
fn a_certificate_without_its_key_is_refused_at_start() {
    let settings = ferabido_cove::config::HttpSettings {
        tls_cert_file: Some("/nonexistent/cert.pem".into()),
        ..Default::default()
    };
    assert!(settings.validate_tls().is_err());
    let paired = ferabido_cove::config::HttpSettings {
        tls_cert_file: Some("/nonexistent/cert.pem".into()),
        tls_key_file: Some("/nonexistent/key.pem".into()),
        ..Default::default()
    };
    assert!(paired.validate_tls().is_ok());
    assert!(
        ferabido_cove::tls::Certificates::load(
            Path::new("/nonexistent/cert.pem"),
            Path::new("/nonexistent/key.pem")
        )
        .is_err()
    );
}

#[tokio::test]
async fn readyz_answers_and_metrics_are_off_by_default() {
    let server = TestServer::start().await;
    let base = server.base_url();
    let http = reqwest::Client::new();
    let ready = http.get(format!("{base}/readyz")).send().await.unwrap();
    assert_eq!(ready.status(), 200);
    assert_eq!(ready.text().await.unwrap(), "ready\n");
    let metrics = http.get(format!("{base}/metrics")).send().await.unwrap();
    assert!(
        !metrics.text().await.unwrap().contains("cove_build_info"),
        "no metrics unless switched on"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn metrics_need_the_token_and_report_the_counters() {
    let dir = tempfile::tempdir().unwrap();
    let token_file = dir.path().join("metrics.token");
    std::fs::write(&token_file, "s3cret-scrape-token\n").unwrap();
    let server = TestServer::builder()
        .settings(move |s| {
            s.metrics.enabled = true;
            s.metrics.token_file = Some(token_file);
        })
        .start()
        .await;
    let base = server.base_url();
    let http = reqwest::Client::new();
    // Some traffic first.
    http.get(format!("{base}/healthz")).send().await.unwrap();
    http.get(format!("{base}/no/such/path")).send().await.unwrap();

    let without = http.get(format!("{base}/metrics")).send().await.unwrap();
    assert_eq!(without.status(), 401);
    let wrong = http
        .get(format!("{base}/metrics"))
        .bearer_auth("not-the-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let right = http
        .get(format!("{base}/metrics"))
        .bearer_auth("s3cret-scrape-token")
        .send()
        .await
        .unwrap();
    assert_eq!(right.status(), 200);
    assert!(
        right.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    let text = right.text().await.unwrap();
    for needle in [
        "cove_build_info{version=",
        "cove_http_requests_total{class=\"2xx\"}",
        "cove_http_requests_total{class=\"4xx\"}",
        "cove_git_calls_total",
        "cove_db_queries_total",
        "cove_tool_calls_total{outcome=\"ok\"}",
        "cove_repositories 0",
    ] {
        assert!(text.contains(needle), "missing {needle} in\n{text}");
    }
    assert!(!text.contains("s3cret"), "the token is never reported");
    server.shutdown().await;
}

#[tokio::test]
async fn metrics_without_a_token_answer_the_machine_itself_only() {
    let server = TestServer::builder()
        .settings(|s| s.metrics.enabled = true)
        .start()
        .await;
    let base = server.base_url();
    let http = reqwest::Client::new();
    assert_eq!(
        http.get(format!("{base}/metrics")).send().await.unwrap().status(),
        200
    );
    // Through a reverse proxy on the same machine the peer is loopback too: the header gives it away.
    let proxied = http
        .get(format!("{base}/metrics"))
        .header("x-forwarded-for", "203.0.113.9")
        .send()
        .await
        .unwrap();
    assert_eq!(proxied.status(), 401);
    server.shutdown().await;
}

// ---------------------------------------------------------------------------------------------------------
// The command line

fn run(cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferabido-cove"));
    cmd.args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(std::env::vars().filter(|(key, _)| key.starts_with("COVE_TEST_POSTGRES")))
        .env("COVE_TEST_POSTGRES_OWNER_PID", std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd.output().expect("run ferabido-cove")
}

fn text(output: &Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn backup_restore_and_doctor_round_trip_on_the_command_line() {
    // The archive holds a SQLite snapshot; a PostgreSQL instance is backed up with pg_dump.
    if cove_store::POSTGRES {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path();
    let data = cwd.join("data");
    std::fs::create_dir(&data).unwrap();
    let data_arg = data.to_str().unwrap();
    let base = ["--base-url", "https://git.example.org"];
    let common = |rest: &[&str]| -> Vec<String> {
        ["--data-dir", data_arg]
            .iter()
            .chain(base.iter())
            .chain(rest.iter())
            .map(|s| (*s).to_owned())
            .collect()
    };
    let go = |dir: &Path, args: Vec<String>| {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run(dir, &refs)
    };

    let created = go(
        cwd,
        common(&[
            "admin",
            "user",
            "create",
            "alice",
            "--email",
            "alice@example.org",
            "--admin",
        ]),
    );
    assert!(created.status.success(), "{}", text(&created));

    // A backup of a stopped instance, to a relative path.
    let backup = go(cwd, common(&["backup", "b.tar.gz"]));
    assert!(backup.status.success(), "{}", text(&backup));
    assert!(String::from_utf8_lossy(&backup.stdout).contains("backup written to"));
    assert!(cwd.join("b.tar.gz").is_file());
    // Never over an existing file.
    assert!(!go(cwd, common(&["backup", "b.tar.gz"])).status.success());

    // Restore into a new directory, and into a used one (refused).
    let restored = cwd.join("restored");
    let restore_args = |dir: &Path| -> Vec<String> {
        [
            "--data-dir",
            dir.to_str().unwrap(),
            "restore",
            cwd.join("b.tar.gz").to_str().unwrap(),
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
    };
    let done = go(cwd, restore_args(&restored));
    assert!(done.status.success(), "{}", text(&done));
    assert!(
        !go(cwd, restore_args(&data)).status.success(),
        "a used directory is refused"
    );

    // The restored instance passes the doctor and has its user.
    let doctor = go(
        cwd,
        [
            "--data-dir",
            restored.to_str().unwrap(),
            "--base-url",
            "https://git.example.org",
            "doctor",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect(),
    );
    assert!(doctor.status.success(), "{}", text(&doctor));
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("no problems"));
    let users = go(
        cwd,
        ["--data-dir", restored.to_str().unwrap(), "admin", "user", "list"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    );
    assert!(
        String::from_utf8_lossy(&users.stdout).contains("alice"),
        "{}",
        text(&users)
    );

    // Damage: an orphan directory; the doctor fails, `--repair` repairs, the next run passes.
    let orphan: PathBuf = restored.join("repos/67/4711.git");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let doctor_args = |extra: &[&str]| -> Vec<String> {
        [
            "--data-dir",
            restored.to_str().unwrap(),
            "--base-url",
            "https://git.example.org",
            "doctor",
        ]
        .iter()
        .chain(extra.iter())
        .map(|s| (*s).to_owned())
        .collect()
    };
    let broken = go(cwd, doctor_args(&[]));
    assert_eq!(broken.status.code(), Some(1), "{}", text(&broken));
    assert!(String::from_utf8_lossy(&broken.stdout).contains("repository_directory_orphan"));
    let repaired = go(cwd, doctor_args(&["--repair"]));
    assert!(repaired.status.success(), "{}", text(&repaired));
    assert!(!orphan.exists());
    assert!(go(cwd, doctor_args(&[])).status.success());
}

#[test]
fn the_service_unit_can_be_printed() {
    let tmp = tempfile::tempdir().unwrap();
    let out = run(
        tmp.path(),
        &[
            "--data-dir",
            "/var/lib/ferabido-cove",
            "service",
            "install",
            "--print",
            "--with-backup-timer",
            "--binary",
            "/usr/local/bin/ferabido-cove",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("ExecStart=/usr/local/bin/ferabido-cove --data-dir /var/lib/ferabido-cove serve")
    );
    assert!(stdout.contains("ferabido-cove-backup.timer"));
}

#[test]
fn healthcheck_asks_a_running_instance() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(TestServer::start());
    let url = format!("{}/healthz", server.base_url());
    let tmp = tempfile::tempdir().unwrap();
    let ok = run(tmp.path(), &["healthcheck", "--url", &url]);
    assert!(ok.status.success(), "{}", text(&ok));
    let bad = run(
        tmp.path(),
        &["healthcheck", "--url", "http://127.0.0.1:1/healthz"],
    );
    assert!(!bad.status.success());
    rt.block_on(server.shutdown());
}

#[tokio::test]
async fn an_instance_under_a_sub_path_answers_below_the_prefix_and_at_the_root() {
    let server = TestServer::builder()
        .settings(|s| s.base_url = Some("https://example.org/forge".to_owned()))
        .start()
        .await;
    let http = reqwest::Client::new();
    let base = server.base_url();
    for path in ["/healthz", "/forge/healthz", "/readyz", "/forge/readyz"] {
        let response = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
    }
    // The MCP endpoint is below the prefix, like the clone URLs and the OAuth metadata the instance
    // advertises.
    let mcp = http.get(format!("{base}/forge/mcp")).send().await.unwrap();
    assert_ne!(mcp.status(), 404, "the MCP endpoint answers below the prefix");
    assert_eq!(
        ferabido_cove::app::base_path(server.instance().settings()).as_deref(),
        Some("/forge")
    );
    server.shutdown().await;
}
