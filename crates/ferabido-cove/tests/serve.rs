//! End-to-end test of `ferabido-cove serve` (the M00 acceptance): the binary, started with no configuration on
//! an empty data directory, answers /healthz, stops cleanly on SIGTERM and leaves the documented layout.
//!
//! The binary runs in an empty working directory with a cleared environment (only `PATH`), so neither a
//! `config.toml` nor `COVE_*` variables of the machine can reach it.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);

/// A started server process; killed when dropped (a failing test leaves nothing running).
struct Server {
    child: Child,
    banner: Vec<String>,
    addr: SocketAddr,
    lines: mpsc::Receiver<String>,
}

impl Server {
    /// The next line of stdout after the banner's `http` line.
    fn next_line(&self) -> String {
        self.lines.recv_timeout(TIMEOUT).expect("another line on stdout")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(cwd: &Path, data: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferabido-cove"));
    cmd.arg("--data-dir")
        .arg(data)
        .args(["--listen", "127.0.0.1:0"])
        .current_dir(cwd)
        .env_clear()
        .envs(std::env::vars().filter(|(key, _)| key.starts_with("COVE_TEST_POSTGRES")))
        .env("COVE_TEST_POSTGRES_OWNER_PID", std::process::id().to_string())
        .env("COVE_SSH_LISTEN", "127.0.0.1:0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd
}

/// Starts the server and reads its banner up to the `http` line.
fn start(cwd: &Path, data: &Path) -> Server {
    let mut child = command(cwd, data).spawn().expect("start ferabido-cove");
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + TIMEOUT;
    let mut banner = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(line) => {
                let http = line.trim_start().strip_prefix("http").map(str::trim);
                banner.push(line.clone());
                if let Some(url) = http {
                    let addr = url
                        .strip_prefix("http://")
                        .and_then(|a| a.parse().ok())
                        .unwrap_or_else(|| panic!("bad http line in banner: {line:?}"));
                    return Server {
                        child,
                        banner,
                        addr,
                        lines: rx,
                    };
                }
            }
            Err(_) => {
                let _ = child.kill();
                let output = child.wait_with_output().expect("collect output");
                panic!(
                    "no banner from ferabido-cove; got {banner:?}, stderr:\n{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
    }
}

/// A plain HTTP/1.1 GET; returns status line and body.
fn get(addr: SocketAddr, path: &str) -> (String, String) {
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT).expect("connect");
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    let (head, body) = response.split_once("\r\n\r\n").expect("header end");
    let status = head.lines().next().unwrap_or_default().to_owned();
    (status, body.to_owned())
}

/// Sends SIGTERM through the `kill` program and waits for the exit.
fn terminate(mut server: Server) -> (ExitStatus, String) {
    let pid = server.child.id().to_string();
    let status = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -TERM {pid} failed");
    let deadline = Instant::now() + TIMEOUT;
    let exit = loop {
        if let Some(exit) = server.child.try_wait().unwrap() {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "ferabido-cove did not stop after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    if let Some(mut pipe) = server.child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    (exit, stderr)
}

#[test]
fn serve_on_an_empty_data_directory_answers_healthz_and_stops_on_sigterm() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();
    let data = tmp.path().join("data");

    let server = start(&cwd, &data);
    assert!(
        server.banner[0].starts_with("ferabido-cove 0."),
        "{:?}",
        server.banner
    );
    let data_line = format!("data      {} (created)", data.display());
    assert!(
        server.banner.iter().any(|l| l.trim() == data_line),
        "{:?}",
        server.banner
    );

    // The SSH listener comes next (on a random loopback port here, see `command`).
    let ssh_line = server.next_line();
    assert!(
        ssh_line.trim().starts_with("ssh       127.0.0.1:"),
        "{ssh_line:?}"
    );

    // Without an administrator the banner says what to run (E04.3).
    assert_eq!(
        server.next_line().trim(),
        format!(
            "no administrator yet - create one:  ferabido-cove --data-dir {} admin user create --admin --email <address> <name>",
            data.display()
        )
    );

    let (status, body) = get(server.addr, "/healthz");
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert_eq!(body, "ok\n");
    assert!(
        data.join("control.sock").exists(),
        "the control socket exists while the server runs"
    );

    // A second instance on the same data directory is refused while the first runs.
    let second = command(&cwd, &data).output().expect("run a second ferabido-cove");
    assert!(!second.status.success(), "the second instance started");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("error: another ferabido-cove instance is using"),
        "{stderr}"
    );

    let (exit, stderr) = terminate(server);
    assert_eq!(exit.code(), Some(0), "stderr:\n{stderr}");

    // The documented layout (docs/concept/07-setup-and-operations.md).
    for file in ["ferabido-cove.db", "VERSION", "lock", "secret.key"] {
        if file == "ferabido-cove.db" && cove_store::POSTGRES {
            continue;
        }
        assert!(data.join(file).is_file(), "{file} missing");
    }
    for dir in ["repos", "cache", "ssh", "attachments", "backups", "trash"] {
        assert!(data.join(dir).is_dir(), "{dir}/ missing");
    }
    assert!(
        !data.join("control.sock").exists(),
        "the control socket is removed at shutdown"
    );
    // Nothing was written outside the data directory.
    assert_eq!(std::fs::read_dir(&cwd).unwrap().count(), 0);

    // With an administrator (created on the stopped instance) a restart adopts the existing directory
    // and the banner says how to connect an MCP client (E03.6).
    let created = Command::new(env!("CARGO_BIN_EXE_ferabido-cove"))
        .arg("--data-dir")
        .arg(&data)
        .args([
            "admin",
            "user",
            "create",
            "root",
            "--admin",
            "--email",
            "root@example.org",
        ])
        .current_dir(&cwd)
        .env_clear()
        .envs(std::env::vars().filter(|(key, _)| key.starts_with("COVE_TEST_POSTGRES")))
        .env("COVE_TEST_POSTGRES_OWNER_PID", std::process::id().to_string())
        .output()
        .expect("run ferabido-cove admin");
    assert!(created.status.success(), "{created:?}");
    let again = start(&cwd, &data);
    let data_line = format!("data      {}", data.display());
    assert!(
        again.banner.iter().any(|l| l.trim() == data_line),
        "{:?}",
        again.banner
    );
    assert!(again.next_line().trim().starts_with("ssh       127.0.0.1:"));
    assert_eq!(
        again.next_line().trim(),
        format!(
            "connect an MCP client:  claude mcp add --transport http ferabido http://{}/mcp --header \"Authorization: Bearer <access token>\"",
            again.addr
        )
    );
    let (exit, stderr) = terminate(again);
    assert_eq!(exit.code(), Some(0), "stderr:\n{stderr}");
}
