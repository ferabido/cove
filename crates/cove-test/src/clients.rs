//! Real `git` and `ferabido` client programs, run in an isolated environment.
//!
//! These helpers are the only sanctioned way for tests to start client programs (docs/dev/testing.md):
//!
//! - The environment is cleared. Only `PATH` is kept; `HOME`, `XDG_*_HOME` and `TMPDIR` point into a
//!   temporary directory ([`ClientEnv`]), `GIT_CONFIG_NOSYSTEM=1` and `GIT_ATTR_NOSYSTEM=1` switch off the
//!   system files, `GIT_CONFIG_GLOBAL` names `<tmp>/home/.gitconfig`, and `GIT_CEILING_DIRECTORIES` stops
//!   repository discovery at the temporary directory. The machine's git configuration is never read or
//!   written.
//! - Author, committer and their dates are fixed ([`AUTHOR_NAME`], [`AUTHOR_EMAIL`], [`FIXED_TIME`]), so
//!   the same commands create the same object ids. `LANG=C`, `LC_ALL=C` and `TZ=UTC` fix messages and
//!   dates; `GIT_TERMINAL_PROMPT=0` keeps a client from waiting for a password.
//! - Every process is recorded in the registry of [`crate::processes`], so the check for processes started
//!   by the server never reports it.
//!
//! A client that is not installed is skipped: [`GitClient::find`] and [`FerabidoClient::find`] print a notice
//! and return `None`, unless `COVE_TEST_REQUIRE_CLIENTS=1` is set; then they panic. `COVE_TEST_GIT` and
//! `COVE_TEST_FERABIDO` name the programs explicitly; otherwise `git` and `ferabido` are looked up on `PATH`.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::Write;
use std::ops::Deref;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::Arc;

use tempfile::TempDir;

use crate::processes;

/// Set to `1` to make a missing client a test failure instead of a skipped test (CI sets it).
pub const REQUIRE_CLIENTS_VAR: &str = "COVE_TEST_REQUIRE_CLIENTS";
/// Path of the `git` program to use instead of the one on `PATH`.
pub const GIT_VAR: &str = "COVE_TEST_GIT";
/// Path of the `ferabido` program to use instead of the one on `PATH`.
pub const FERABIDO_VAR: &str = "COVE_TEST_FERABIDO";

/// Path of the `git-lfs` program to use instead of the one on `PATH`.
pub const GIT_LFS_VAR: &str = "COVE_TEST_GIT_LFS";

/// Author and committer name of every client.
pub const AUTHOR_NAME: &str = "Cove Test";
/// Author and committer e-mail of every client.
pub const AUTHOR_EMAIL: &str = "test@cove.invalid";
/// Author and committer date of every client unless overridden: 2026-01-01T00:00:00Z, in seconds.
pub const FIXED_TIME: i64 = 1_767_225_600;

/// The global configuration every isolated client starts with.
const GLOBAL_CONFIG: &str = "\
# Written by cove-test: the global configuration of the isolated clients.
[init]
\tdefaultBranch = main
[gc]
\tauto = 0
[maintenance]
\tauto = false
[advice]
\tdetachedHead = false
";

/// A git date for `seconds` after the Unix epoch, in UTC: `"<seconds> +0000"`.
pub fn git_date(seconds: i64) -> String {
    format!("{seconds} +0000")
}

/// A temporary directory that is the whole world of the client programs: home, XDG directories, global
/// git configuration and a work directory. Deleted when dropped.
#[derive(Debug)]
pub struct ClientEnv {
    root: TempDir,
    extra: std::sync::Mutex<Vec<(OsString, OsString)>>,
}

impl Default for ClientEnv {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientEnv {
    /// Creates the directory with `home/`, `config/`, `cache/`, `data/`, `state/`, `tmp/`, `work/` and the
    /// global configuration `home/.gitconfig`.
    pub fn new() -> ClientEnv {
        let root = tempfile::Builder::new()
            .prefix("cove-clients-")
            .tempdir()
            .expect("create the temporary directory of the clients");
        for dir in ["home", "config", "cache", "data", "state", "tmp", "work"] {
            std::fs::create_dir(root.path().join(dir)).expect("create a client directory");
        }
        let env = ClientEnv {
            root,
            extra: std::sync::Mutex::default(),
        };
        std::fs::write(env.global_config(), GLOBAL_CONFIG).expect("write the global git configuration");
        env
    }

    /// The temporary directory; everything a client may touch is below it.
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// `HOME` of the clients.
    pub fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    /// `XDG_CONFIG_HOME` of the clients.
    pub fn xdg_config_home(&self) -> PathBuf {
        self.root().join("config")
    }

    /// `GIT_CONFIG_GLOBAL`: the global configuration file, `home/.gitconfig`.
    pub fn global_config(&self) -> PathBuf {
        self.home().join(".gitconfig")
    }

    /// An empty directory to run commands in and to create repositories below.
    pub fn work_dir(&self) -> PathBuf {
        self.root().join("work")
    }

    /// Sets a variable for every client process that shares this environment from now on
    /// (`GIT_SSH_COMMAND` for the clients of an SSH test). A command's own [`ClientCommand::env`] wins.
    pub fn set_var(&self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) {
        let mut extra = self.extra.lock().unwrap_or_else(|e| e.into_inner());
        let key = key.as_ref().to_owned();
        extra.retain(|(k, _)| *k != key);
        extra.push((key, value.as_ref().to_owned()));
    }

    /// The complete environment of a client process.
    pub fn vars(&self) -> Vec<(OsString, OsString)> {
        let root = self.root();
        let mut vars: Vec<(OsString, OsString)> = Vec::new();
        let mut set = |key: &str, value: &OsStr| vars.push((key.into(), value.to_owned()));
        if let Some(path) = std::env::var_os("PATH") {
            set("PATH", &path);
        }
        set("HOME", self.home().as_os_str());
        set("XDG_CONFIG_HOME", self.xdg_config_home().as_os_str());
        set("XDG_CACHE_HOME", root.join("cache").as_os_str());
        set("XDG_DATA_HOME", root.join("data").as_os_str());
        set("XDG_STATE_HOME", root.join("state").as_os_str());
        set("TMPDIR", root.join("tmp").as_os_str());
        set("GIT_CONFIG_NOSYSTEM", "1".as_ref());
        set("GIT_ATTR_NOSYSTEM", "1".as_ref());
        set("GIT_CONFIG_GLOBAL", self.global_config().as_os_str());
        set("GIT_CEILING_DIRECTORIES", root.as_os_str());
        set("GIT_TERMINAL_PROMPT", "0".as_ref());
        set("GIT_ADVICE", "0".as_ref());
        set("GIT_PAGER", "cat".as_ref());
        set("PAGER", "cat".as_ref());
        set("GIT_EDITOR", "true".as_ref());
        set("GIT_AUTHOR_NAME", AUTHOR_NAME.as_ref());
        set("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL.as_ref());
        set("GIT_COMMITTER_NAME", AUTHOR_NAME.as_ref());
        set("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL.as_ref());
        let date = git_date(FIXED_TIME);
        set("GIT_AUTHOR_DATE", date.as_ref());
        set("GIT_COMMITTER_DATE", date.as_ref());
        set("LANG", "C".as_ref());
        set("LC_ALL", "C".as_ref());
        set("TZ", "UTC".as_ref());
        vars.extend(
            self.extra
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned(),
        );
        vars
    }
}

/// A client program bound to an isolated environment. Cheap to clone; clones share the environment.
#[derive(Clone, Debug)]
pub struct Client {
    name: &'static str,
    program: PathBuf,
    env: Arc<ClientEnv>,
}

impl Client {
    /// `git` or `ferabido`.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The program that runs.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The isolated environment of this client.
    pub fn env(&self) -> &Arc<ClientEnv> {
        &self.env
    }

    /// A command to run in `dir`; add arguments, then [`run`](ClientCommand::run),
    /// [`output`](ClientCommand::output) or [`spawn`](ClientCommand::spawn).
    pub fn command(&self, dir: impl AsRef<Path>) -> ClientCommand<'_> {
        let dir = dir.as_ref().to_owned();
        let mut command = Command::new(&self.program);
        command.env_clear().envs(self.env.vars()).current_dir(&dir);
        ClientCommand {
            client: self,
            command,
            dir,
            args: Vec::new(),
            stdin: None,
        }
    }

    /// Runs the client in `dir` with `args`, asserts that it succeeds and returns its standard output.
    #[track_caller]
    pub fn run<I, S>(&self, dir: impl AsRef<Path>, args: I) -> String
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command(dir).args(args).run()
    }

    /// Runs the client in `dir` with `args` and returns what happened, successful or not.
    pub fn output<I, S>(&self, dir: impl AsRef<Path>, args: I) -> ClientOutput
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command(dir).args(args).output()
    }
}

/// A client command being built: arguments, extra variables, standard input.
pub struct ClientCommand<'a> {
    client: &'a Client,
    command: Command,
    dir: PathBuf,
    args: Vec<OsString>,
    stdin: Option<Vec<u8>>,
}

impl fmt::Debug for ClientCommand<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

impl ClientCommand<'_> {
    /// Adds arguments.
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        for arg in args {
            self.args.push(arg.as_ref().to_owned());
        }
        self
    }

    /// Sets or overrides one environment variable, for example `GIT_AUTHOR_DATE` for one commit.
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.command.env(key, value);
        self
    }

    /// Feeds `input` to the standard input (otherwise it is empty).
    pub fn stdin(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(input.into());
        self
    }

    fn describe(&self) -> String {
        let args: Vec<String> = self
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        format!(
            "`{} {}` in {}",
            self.client.name,
            args.join(" "),
            self.dir.display()
        )
    }

    /// Runs the command, asserts that it succeeds and returns its standard output.
    #[track_caller]
    pub fn run(self) -> String {
        let output = self.output();
        output.assert_success();
        output.stdout()
    }

    /// Runs the command to its end and returns what happened.
    #[track_caller]
    pub fn output(self) -> ClientOutput {
        let input = self.stdin.clone();
        let mut running = self.start(input.is_some());
        if let Some(input) = input {
            let mut stdin = running.child.as_mut().and_then(|c| c.stdin.take());
            // A writer thread, so a client that answers while it reads cannot block on a full pipe.
            let writer = std::thread::spawn(move || {
                if let Some(stdin) = stdin.as_mut() {
                    let _ = stdin.write_all(&input);
                }
            });
            let output = running.wait();
            let _ = writer.join();
            return output;
        }
        running.wait()
    }

    /// Starts the command with piped standard input, output and error, and returns at once. Use it for
    /// long-running clients; [`RunningClient::wait`] ends it.
    #[track_caller]
    pub fn spawn(self) -> RunningClient {
        self.start(true)
    }

    #[track_caller]
    fn start(mut self, piped_stdin: bool) -> RunningClient {
        let description = self.describe();
        self.command
            .args(&self.args)
            .stdin(if piped_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = match processes::spawn(&mut self.command) {
            Ok(child) => child,
            Err(e) => panic!("cannot start {description}: {e}"),
        };
        RunningClient {
            pid: child.id(),
            child: Some(child),
            description,
        }
    }
}

/// A client process that is still running. Dropping it kills the process.
#[derive(Debug)]
pub struct RunningClient {
    child: Option<Child>,
    pid: u32,
    description: String,
}

impl RunningClient {
    /// Its process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Its standard input, until [`close_stdin`](Self::close_stdin) or [`wait`](Self::wait).
    pub fn stdin(&mut self) -> Option<&mut ChildStdin> {
        self.child.as_mut().and_then(|c| c.stdin.as_mut())
    }

    /// Closes the standard input (the client sees end of file).
    pub fn close_stdin(&mut self) {
        if let Some(child) = self.child.as_mut() {
            drop(child.stdin.take());
        }
    }

    /// Closes the standard input, waits for the end and collects the output.
    pub fn wait(mut self) -> ClientOutput {
        self.close_stdin();
        let child = self.child.take().expect("a running client has its process");
        let result = child.wait_with_output();
        processes::forget(self.pid);
        let output = result.unwrap_or_else(|e| panic!("cannot wait for {}: {e}", self.description));
        ClientOutput {
            status: output.status,
            stdout: output.stdout,
            stderr: output.stderr,
            description: std::mem::take(&mut self.description),
        }
    }
}

impl Drop for RunningClient {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            processes::forget(self.pid);
        }
    }
}

/// What a finished client did.
#[derive(Clone)]
pub struct ClientOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    description: String,
}

impl fmt::Debug for ClientOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientOutput")
            .field("command", &self.description)
            .field("status", &self.status)
            .field("stdout", &self.stdout())
            .field("stderr", &self.stderr())
            .finish()
    }
}

impl ClientOutput {
    /// The exit status.
    pub fn status(&self) -> ExitStatus {
        self.status
    }

    /// Whether the client exited with 0.
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// Standard output as text (invalid UTF-8 replaced).
    pub fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Standard output as bytes.
    pub fn stdout_bytes(&self) -> &[u8] {
        &self.stdout
    }

    /// Standard error as text (invalid UTF-8 replaced).
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    /// Panics with the command, the status and both outputs unless the client succeeded.
    #[track_caller]
    pub fn assert_success(&self) -> &Self {
        if !self.success() {
            panic!(
                "{} failed with {}\nstdout:\n{}\nstderr:\n{}",
                self.description,
                self.status,
                self.stdout(),
                self.stderr()
            );
        }
        self
    }

    /// Panics unless the client failed.
    #[track_caller]
    pub fn assert_failure(&self) -> &Self {
        if self.success() {
            panic!(
                "{} succeeded, but should have failed\nstdout:\n{}",
                self.description,
                self.stdout()
            );
        }
        self
    }
}

/// The real `git` program in an isolated environment.
#[derive(Clone, Debug)]
pub struct GitClient(Client);

/// The real `ferabido` program (the command line of the ferabido project) in an isolated environment.
#[derive(Clone, Debug)]
pub struct FerabidoClient(Client);

impl GitClient {
    /// `git` from `COVE_TEST_GIT` or `PATH`, with a new [`ClientEnv`]. `None` (after a notice on stderr)
    /// when it is not installed; a panic instead when `COVE_TEST_REQUIRE_CLIENTS=1`.
    #[track_caller]
    pub fn find() -> Option<GitClient> {
        find_program("git", GIT_VAR).map(|program| GitClient(client("git", program, None)))
    }

    /// Like [`find`](Self::find), sharing an existing environment (for example the one of an ferabido client).
    #[track_caller]
    pub fn find_in(env: Arc<ClientEnv>) -> Option<GitClient> {
        find_program("git", GIT_VAR).map(|program| GitClient(client("git", program, Some(env))))
    }
}

/// The directory of the `git-lfs` program (from `COVE_TEST_GIT_LFS` or `PATH`), to put in front of `PATH`
/// so that `git lfs` finds it. `None` (after a notice on stderr) when it is not installed; a panic instead
/// when `COVE_TEST_REQUIRE_CLIENTS=1`.
#[track_caller]
pub fn git_lfs_dir() -> Option<PathBuf> {
    find_program("git-lfs", GIT_LFS_VAR).and_then(|program| program.parent().map(PathBuf::from))
}

/// The value of `PATH` with `dir` in front.
pub fn path_with(dir: &Path) -> std::ffi::OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap_or_default()
}

impl FerabidoClient {
    /// `ferabido` from `COVE_TEST_FERABIDO` or `PATH`, with a new [`ClientEnv`]. `None` (after a notice on stderr)
    /// when it is not installed; a panic instead when `COVE_TEST_REQUIRE_CLIENTS=1`.
    #[track_caller]
    pub fn find() -> Option<FerabidoClient> {
        find_program("ferabido", FERABIDO_VAR)
            .map(|program| FerabidoClient(client("ferabido", program, None)))
    }

    /// Like [`find`](Self::find), sharing an existing environment (for example the one of a git client).
    #[track_caller]
    pub fn find_in(env: Arc<ClientEnv>) -> Option<FerabidoClient> {
        find_program("ferabido", FERABIDO_VAR)
            .map(|program| FerabidoClient(client("ferabido", program, Some(env))))
    }
}

impl Deref for GitClient {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.0
    }
}

impl Deref for FerabidoClient {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.0
    }
}

fn client(name: &'static str, program: PathBuf, env: Option<Arc<ClientEnv>>) -> Client {
    Client {
        name,
        program,
        env: env.unwrap_or_else(|| Arc::new(ClientEnv::new())),
    }
}

/// Whether `COVE_TEST_REQUIRE_CLIENTS=1` is set.
pub fn clients_required() -> bool {
    std::env::var_os(REQUIRE_CLIENTS_VAR).is_some_and(|v| v == "1")
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[track_caller]
fn find_program(name: &str, var: &str) -> Option<PathBuf> {
    if let Some(value) = std::env::var_os(var).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(value);
        // An explicit setting that is wrong is an error, never a skipped test.
        assert!(
            is_executable(&path),
            "{var} is set to {}, which is not an executable file",
            path.display()
        );
        return Some(path);
    }
    let found = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(name))
            .find(|candidate| is_executable(candidate))
    });
    if found.is_none() {
        if clients_required() {
            panic!(
                "the {name} client is required ({REQUIRE_CLIENTS_VAR}=1) but was not found: \
                 set {var} or put {name} on PATH"
            );
        }
        // Not captured by the test runner on purpose: a skipped test should be visible.
        let _ = writeln!(
            std::io::stderr(),
            "note: skipping a test that needs the {name} client: not found (set {var} or put {name} on \
             PATH; {REQUIRE_CLIENTS_VAR}=1 makes this a failure)"
        );
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_points_into_the_temporary_directory() {
        let env = ClientEnv::new();
        let vars = env.vars();
        let get = |k: &str| {
            vars.iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| PathBuf::from(v))
                .unwrap_or_else(|| panic!("{k} missing"))
        };
        for key in [
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "TMPDIR",
            "GIT_CONFIG_GLOBAL",
            "GIT_CEILING_DIRECTORIES",
        ] {
            assert!(get(key).starts_with(env.root()), "{key}");
        }
        assert_eq!(get("GIT_CONFIG_NOSYSTEM"), PathBuf::from("1"));
        assert_eq!(get("GIT_AUTHOR_DATE"), PathBuf::from("1767225600 +0000"));
        assert!(env.global_config().is_file());
        assert!(env.work_dir().is_dir());
        // Nothing of the test process leaks in except PATH.
        assert!(vars.iter().all(|(k, _)| k != "USER" && k != "SSH_AUTH_SOCK"));
    }
}
