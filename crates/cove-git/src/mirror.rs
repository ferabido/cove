//! Transfers with other servers (E18.1 to E18.3; docs/dev/mirrors.md): importing a repository from a URL,
//! following a remote (pull mirror) and copying to one (push mirror).
//!
//! All of it runs through the library's own transfer code, in process: `http://` and `https://` remotes
//! over the library's HTTP client, `ssh://` and scp-like remotes over a [`SshDialer`] the wiring supplies
//! (the library's `Connector`), so no `git` and no `ssh` program is ever started. Without a dialer an SSH
//! remote is refused with [`GitError::Library`] saying so.
//!
//! Two safeguards sit in this layer, the rest (the check of the addresses a URL leads to) is the service's:
//!
//! - **No redirects.** The library follows redirects of the first request by default; a redirect could lead
//!   to an address the service did not check, so every handle used here sets `http.followRedirects=false`.
//!   A transfer that stalls (less than a byte a second for 15 s) is given up, so a remote that accepts and
//!   never answers does not hold a worker until the deadline.
//!   Neither a proxy nor any proxy variable is used (`http_proxy("")`).
//! - **Credentials go to one host.** A user name and password are handed out only to the host of the remote's
//!   URL; they appear in no error text of this module and no `Debug` output.
//!
//! An import is made in a **staging directory** next to `repos/`: the transfer may take long and must leave
//! nothing behind when it fails or is cancelled. The service moves the finished repository to its place
//! ([`RepoStorage::install_import`]) after it has the row.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::executor::Deadline;
use crate::{GitError, RemoteFailure, RepoFacts, RepoKey, RepoStorage};

/// A user name and a password (or token) for the remote. Never shown by `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteAuth {
    /// The user name; may be empty (a token that stands alone).
    pub username: String,
    /// The password or token.
    pub password: String,
}

impl std::fmt::Debug for RemoteAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteAuth").finish_non_exhaustive()
    }
}

/// A key pair for an SSH remote.
#[derive(Clone, PartialEq, Eq)]
pub struct SshKeyPair {
    /// The private key in OpenSSH format.
    pub private_key: String,
    /// The public key in the `authorized_keys` form (`ssh-ed25519 AAAA... comment`).
    pub public_key: String,
}

impl std::fmt::Debug for SshKeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshKeyPair").finish_non_exhaustive()
    }
}

/// What an [`SshDialer`] is asked to connect to.
#[derive(Clone)]
pub struct SshRequest {
    /// The host name or address.
    pub host: String,
    /// The port; `None`: 22.
    pub port: Option<u16>,
    /// The user; `None`: `git`.
    pub user: Option<String>,
    /// The command to run on the remote side (`git-upload-pack '<path>'`).
    pub command: String,
    /// The value of `GIT_PROTOCOL` to pass, if any.
    pub git_protocol: Option<String>,
    /// The private key to authenticate with (OpenSSH format).
    pub private_key: String,
    /// The fingerprint (`SHA256:...`) the host key must have; `None`: the first connection, any key is taken
    /// and reported in [`SshRequest::seen_host_key`].
    pub expected_host_key: Option<String>,
    /// Where the dialer puts the fingerprint of the host key it saw.
    pub seen_host_key: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for SshRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshRequest")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// The two halves of a connection to a command on an SSH server.
pub struct SshStreams {
    /// What the command writes.
    pub reader: Box<dyn Read + Send>,
    /// What the command reads.
    pub writer: Box<dyn Write + Send>,
}

/// The SSH client of the server: supplied by the wiring (`ferabido-cove`), because only it may choose an SSH
/// library and the policy for the addresses it connects to.
pub trait SshDialer: Send + Sync + 'static {
    /// Makes a key pair (Ed25519) for a mirror; `comment` ends the public key line.
    ///
    /// # Errors
    /// The reason, as text.
    fn generate_key(&self, comment: &str) -> Result<SshKeyPair, String>;

    /// Opens a connection and runs the command of `request`. Blocks until the stream is usable. The addresses
    /// the host leads to are checked here (the same rules as for HTTP).
    ///
    /// # Errors
    /// The connection or the authentication failed, the address is refused, or the host key does not match.
    fn dial(&self, request: &SshRequest) -> io::Result<SshStreams>;
}

/// How to reach the SSH side of a remote.
#[derive(Clone)]
pub struct SshAccess {
    /// The client.
    pub dialer: Arc<dyn SshDialer>,
    /// The private key of the mirror (OpenSSH format).
    pub private_key: String,
    /// The fingerprint the host key must have; `None` at the first connection.
    pub host_key: Option<String>,
    /// Filled with the fingerprint seen during the transfer.
    pub seen_host_key: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for SshAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshAccess").finish_non_exhaustive()
    }
}

/// A remote repository to transfer with.
#[derive(Clone, Debug)]
pub struct Remote {
    /// The URL, without credentials.
    pub url: String,
    /// The credentials for `http(s)`.
    pub auth: Option<RemoteAuth>,
    /// The way in for `ssh://` and scp-like URLs.
    pub ssh: Option<SshAccess>,
}

/// How far a transfer is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferProgress {
    /// What is being done (`Receiving objects`).
    pub task: String,
    /// How much is done.
    pub done: u64,
    /// The total, when known.
    pub total: Option<u64>,
}

/// Receives the progress of a transfer; called on the blocking thread of the transfer, so it must be cheap.
pub type ProgressSink = Arc<dyn Fn(&TransferProgress) + Send + Sync>;

/// What an import found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportResult {
    /// The branch `HEAD` points to; `None` when the remote has no branch.
    pub default_branch: Option<String>,
    /// The remote has no references at all.
    pub empty: bool,
    /// The branches and tags the import created (at most 500), as pushes see them.
    pub refs: Vec<crate::receive::RefUpdate>,
}

/// What a synchronisation of a pull mirror did.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PullResult {
    /// The references that changed (new, moved, forced, deleted).
    pub changes: Vec<crate::receive::RefUpdate>,
    /// The branch `HEAD` follows now, when it moved.
    pub default_branch: Option<String>,
}

/// What a push to a remote did.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct PushResult {
    /// References created, moved or deleted on the remote.
    pub updated: u64,
    /// References the remote already had.
    pub up_to_date: u64,
}

const HEADS: &str = "+refs/heads/*:refs/heads/*";
const TAGS: &str = "+refs/tags/*:refs/tags/*";

/// The host a credential may be given to, from the remote's URL.
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(stripped) = authority.strip_prefix('[') {
        stripped.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Hands the credentials to one host only.
struct FixedCredentials {
    host: String,
    auth: RemoteAuth,
}

impl ferabido::Credentials for FixedCredentials {
    fn fill(&mut self, cred: &mut ferabido::Credential) -> Result<(), ferabido::CredentialError> {
        let asked = cred
            .host
            .as_ref()
            .map(|h| String::from_utf8_lossy(h).to_ascii_lowercase());
        let asked_host = asked.as_deref().map(|h| {
            if let Some(stripped) = h.strip_prefix('[') {
                stripped.split(']').next().unwrap_or(h)
            } else {
                h.split(':').next().unwrap_or(h)
            }
        });
        if asked_host != Some(self.host.as_str()) {
            return Err(ferabido::CredentialError::Other(
                "the remote asked for credentials for another host".to_owned(),
            ));
        }
        cred.username = Some(self.auth.username.clone().into());
        cred.password = Some(self.auth.password.clone().into());
        Ok(())
    }
}

/// The connector of an SSH remote: the library asks for `ssh://` and scp-like locations only.
struct SshConnector {
    access: SshAccess,
}

impl ferabido::Connector for SshConnector {
    fn connect(&self, request: &ferabido::ConnectRequest) -> io::Result<ferabido::Streams> {
        let streams = self.access.dialer.dial(&SshRequest {
            host: request.host.clone(),
            port: request.port,
            user: request.user.clone(),
            command: request.remote_command(),
            git_protocol: request.git_protocol.clone(),
            private_key: self.access.private_key.clone(),
            expected_host_key: self.access.host_key.clone(),
            seen_host_key: Arc::clone(&self.access.seen_host_key),
        })?;
        Ok(ferabido::Streams::new(streams.reader, streams.writer))
    }
}

/// Whether `url` is one the library reaches over HTTP.
fn is_http(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Whether `url` is an SSH remote (`ssh://` or scp-like `user@host:path`).
pub fn is_ssh_url(url: &str) -> bool {
    if let Some((scheme, _)) = url.split_once("://") {
        return scheme.eq_ignore_ascii_case("ssh");
    }
    // scp-like: a colon before any slash
    match (url.find(':'), url.find('/')) {
        (Some(colon), Some(slash)) => colon < slash,
        (Some(_), None) => true,
        _ => false,
    }
}

fn check_remote(remote: &Remote) -> Result<(), GitError> {
    if is_http(&remote.url) {
        return Ok(());
    }
    if is_ssh_url(&remote.url) {
        if remote.ssh.is_none() {
            return Err(remote_error(
                RemoteFailure::Unsupported,
                "ssh remotes are not supported by this server",
            ));
        }
        return Ok(());
    }
    Err(remote_error(
        RemoteFailure::Unsupported,
        "only http, https and ssh remotes are supported",
    ))
}

fn remote_error(kind: RemoteFailure, detail: impl Into<String>) -> GitError {
    GitError::Remote {
        kind,
        detail: detail.into(),
    }
}

/// The error of a failed transfer: the library's message in one short line (the URLs of this module carry no
/// credentials) and the kind of failure. A refused login is the fixed text "the remote refused the credentials".
fn transfer_error(what: &str, error: &ferabido::Error) -> GitError {
    use ferabido::Error as E;
    let line = |text: String| -> String {
        text.lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(300)
            .collect()
    };
    match error {
        E::Cancelled => GitError::Cancelled,
        E::Authentication { .. } => remote_error(
            RemoteFailure::LoginRefused,
            format!("{what}: the remote refused the credentials"),
        ),
        E::Network { message } => remote_error(
            RemoteFailure::Unreachable,
            format!("{what}: {}", line(message.clone())),
        ),
        other => remote_error(
            RemoteFailure::Failed,
            format!("{what}: {}", line(other.to_string())),
        ),
    }
}

/// `with` applied to every kind of transfer options (they share the setters through a macro, not a trait).
macro_rules! prepare {
    ($options:expr, $remote:expr, $cancel:expr, $progress:expr) => {{
        let mut options = $options.cancel($cancel.clone()).http_proxy("");
        if let Some(auth) = &$remote.auth {
            if let Some(host) = url_host(&$remote.url) {
                options = options.credentials(ferabido::shared_credentials(FixedCredentials {
                    host,
                    auth: auth.clone(),
                }));
            }
        }
        if let Some(access) = &$remote.ssh {
            options = options.connector(Arc::new(SshConnector {
                access: access.clone(),
            }));
        }
        if let Some(sink) = $progress {
            options = options.progress(Arc::new(Mutex::new(ProgressAdapter {
                sink: Arc::clone(sink),
                task: String::new(),
                total: None,
            })));
        }
        options
    }};
}

struct ProgressAdapter {
    sink: ProgressSink,
    task: String,
    total: Option<u64>,
}

impl ferabido::Progress for ProgressAdapter {
    fn start(&mut self, task: &str, total: Option<u64>) {
        self.task = task.to_owned();
        self.total = total;
        (self.sink)(&TransferProgress {
            task: self.task.clone(),
            done: 0,
            total,
        });
    }

    fn advance(&mut self, done: u64) {
        (self.sink)(&TransferProgress {
            task: self.task.clone(),
            done,
            total: self.total,
        });
    }
}

/// Opens the repository at `path` for a transfer: isolated, redirects off.
fn open_for_transfer(path: &std::path::Path) -> Result<ferabido::Repository, GitError> {
    ferabido::OpenOptions::isolated()
        .config_override("http.followRedirects", Some("false"))
        .config_override("http.lowSpeedLimit", Some("1"))
        .config_override("http.lowSpeedTime", Some("15"))
        .open(path)
        .map_err(|e| match e {
            ferabido::Error::NotARepository { .. } => GitError::NotFound,
            e => GitError::Open(e.to_string()),
        })
}

/// The branch the remote's `HEAD` leads to, from what it advertises.
fn remote_head_branch(refs: &[ferabido::RemoteReference]) -> Option<String> {
    let head = refs.iter().find(|r| r.name.as_slice() == b"HEAD")?;
    if let Some(target) = &head.symref_target {
        let target = String::from_utf8_lossy(target);
        if let Some(branch) = target.strip_prefix("refs/heads/") {
            return Some(branch.to_owned());
        }
    }
    let branches: Vec<String> = refs
        .iter()
        .filter_map(|r| {
            let name = String::from_utf8_lossy(&r.name);
            let branch = name.strip_prefix("refs/heads/")?.to_owned();
            (r.id == head.id).then_some(branch)
        })
        .collect();
    for preferred in ["main", "master"] {
        if branches.iter().any(|b| b == preferred) {
            return Some(preferred.to_owned());
        }
    }
    branches.into_iter().next()
}

fn first_branch(refs: &[ferabido::RemoteReference]) -> Option<String> {
    ["main", "master"]
        .iter()
        .find(|want| {
            refs.iter()
                .any(|r| r.name.as_slice() == format!("refs/heads/{want}").as_bytes())
        })
        .map(|b| (*b).to_owned())
        .or_else(|| {
            refs.iter().find_map(|r| {
                String::from_utf8_lossy(&r.name)
                    .strip_prefix("refs/heads/")
                    .map(str::to_owned)
            })
        })
}

fn fetch_into(
    repo: &ferabido::Repository,
    remote: &Remote,
    cancel: &ferabido::Cancel,
    progress: Option<&ProgressSink>,
    prune: bool,
) -> Result<ferabido::FetchOutcome, GitError> {
    let options = ferabido::FetchOptions::new()
        .refspec(HEADS)
        .refspec(TAGS)
        .tags(ferabido::TagFetch::None)
        .write_fetch_head(false)
        .prune(prune)
        .force(true);
    let options = prepare!(options, remote, cancel, progress);
    let outcome = repo
        .fetch(&remote.url, options)
        .map_err(|e| transfer_error("cannot fetch", &e))?;
    if outcome.has_errors() {
        let text = outcome
            .errors
            .first()
            .map_or("a reference was refused", String::as_str);
        let line: String = text.lines().next().unwrap_or("").chars().take(300).collect();
        return Err(remote_error(
            RemoteFailure::Failed,
            format!("cannot fetch: {line}"),
        ));
    }
    Ok(outcome)
}

fn ls_remote(
    repo: &ferabido::Repository,
    remote: &Remote,
    cancel: &ferabido::Cancel,
) -> Result<Vec<ferabido::RemoteReference>, GitError> {
    let options = ferabido::LsRemoteOptions::new();
    let options = prepare!(options, remote, cancel, None::<&ProgressSink>);
    repo.ls_remote(&remote.url, options)
        .map_err(|e| transfer_error("cannot list the remote", &e))
}

impl RepoStorage {
    /// The directory of imports that are not finished (`staging/` next to `repos/`).
    #[must_use]
    pub fn staging_dir(&self) -> PathBuf {
        self.repos_dir()
            .parent()
            .map_or_else(|| PathBuf::from("staging"), |p| p.join("staging"))
    }

    fn staging_path(&self, token: &str) -> Result<PathBuf, GitError> {
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(GitError::Library("invalid staging name".to_owned()));
        }
        Ok(self.staging_dir().join(format!("{token}.git")))
    }

    /// Whether the staging directory `token` exists (for tests and checks).
    #[must_use]
    pub fn staging_exists(&self, token: &str) -> bool {
        self.staging_path(token)
            .is_ok_and(|p| p.symlink_metadata().is_ok())
    }

    /// Fetches all branches and tags of `remote` into a new bare repository in the staging directory `token`
    /// (which must not exist): `HEAD` follows the remote's default branch. Anything that goes wrong,
    /// including a cancelled call, removes the staging directory again.
    ///
    /// # Errors
    /// [`GitError::Library`] (the remote cannot be reached, refuses the credentials, an SSH remote without a
    /// dialer, ...; the text never holds the credentials), [`GitError::Cancelled`],
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn import_remote(
        &self,
        token: &str,
        remote: Remote,
        progress: Option<ProgressSink>,
        deadline: impl Into<Deadline>,
    ) -> Result<ImportResult, GitError> {
        check_remote(&remote)?;
        let path = self.staging_path(token)?;
        self.executor()
            .run("import_remote", deadline, move |cancel| {
                if path.symlink_metadata().is_ok() {
                    return Err(GitError::Init("the staging directory exists".to_owned()));
                }
                let result = import_into(&path, &remote, cancel, progress.as_ref());
                if result.is_err() {
                    let _ = std::fs::remove_dir_all(&path);
                }
                result
            })
            .await
    }

    /// Moves the finished import `token` to the place of repository `id`. Something at that place is a
    /// leftover of an unfinished creation and goes to the trash first.
    ///
    /// # Errors
    /// [`GitError::Library`] when the directory cannot be moved, [`GitError::NotFound`] (no such import),
    /// [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn install_import(
        &self,
        token: &str,
        id: impl Into<RepoKey>,
        deadline: impl Into<Deadline>,
    ) -> Result<(), GitError> {
        let key = id.into();
        let from = self.staging_path(token)?;
        let to = self.path(key);
        let trash_dir = self.trash_dir().to_path_buf();
        self.executor().evict(key);
        self.executor()
            .run("install_import", deadline, move |_| {
                if from.symlink_metadata().is_err() {
                    return Err(GitError::NotFound);
                }
                if to.symlink_metadata().is_ok() {
                    crate::storage::move_to_trash(&to, &trash_dir, key, std::time::SystemTime::now())?;
                }
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| GitError::Library(format!("cannot create {}: {e}", parent.display())))?;
                }
                std::fs::rename(&from, &to)
                    .map_err(|e| GitError::Library(format!("cannot move the import into place: {e}")))
            })
            .await
    }

    /// Brings an existing bare repository into the staging directory `token` (E18.4): `Move` renames it (a
    /// copy and removal across file systems), `Copy` copies it, `Hardlink` links its files (same file system
    /// only; the content then exists once). The source must be a bare repository without symbolic links and
    /// must not lie inside the server's data. Returns what the repository holds, read from the staged copy.
    /// Install it with [`RepoStorage::install_import`]; on any error nothing of it is left in staging.
    ///
    /// # Errors
    /// [`GitError::Library`] (not a bare repository, links inside, source inside the data directory, a copy
    /// that fails), [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn adopt_stage(
        &self,
        token: &str,
        source: PathBuf,
        mode: AdoptMode,
        deadline: impl Into<Deadline>,
    ) -> Result<RepoFacts, GitError> {
        let to = self.staging_path(token)?;
        let data = self.repos_dir().parent().map(std::path::Path::to_path_buf);
        self.executor()
            .run("adopt_stage", deadline, move |cancel| {
                let result = adopt_stage_blocking(&source, &to, mode, data.as_deref(), cancel);
                if result.is_err() && mode != AdoptMode::Move {
                    let _ = std::fs::remove_dir_all(&to);
                }
                result
            })
            .await
    }

    /// Removes the staging directory `token`; missing is fine.
    ///
    /// # Errors
    /// [`GitError::Library`], [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn discard_import(&self, token: &str, deadline: impl Into<Deadline>) -> Result<(), GitError> {
        let path = self.staging_path(token)?;
        self.executor()
            .run(
                "discard_import",
                deadline,
                move |_| match std::fs::remove_dir_all(&path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(GitError::Library(format!(
                        "cannot remove the staging directory: {e}"
                    ))),
                },
            )
            .await
    }

    /// Brings repository `id` up to date with `remote`: every branch and tag is made equal to the remote's
    /// (also when that is not a fast-forward), references the remote lacks are deleted, `HEAD` follows the
    /// remote's default branch. Refs outside `refs/heads/` and `refs/tags/` are not touched.
    ///
    /// # Errors
    /// As [`RepoStorage::import_remote`], and [`GitError::NotFound`] (no such repository).
    pub async fn pull_remote(
        &self,
        id: impl Into<RepoKey>,
        remote: Remote,
        progress: Option<ProgressSink>,
        deadline: impl Into<Deadline>,
    ) -> Result<PullResult, GitError> {
        check_remote(&remote)?;
        let key = id.into();
        let path = self.path(key);
        let result = self
            .executor()
            .run("pull_remote", deadline, move |cancel| {
                let repo = open_for_transfer(&path)?;
                let refs = ls_remote(&repo, &remote, cancel)?;
                let outcome = fetch_into(&repo, &remote, cancel, progress.as_ref(), true)?;
                let changes = outcome
                    .updates
                    .iter()
                    .filter_map(|u| {
                        use ferabido::FetchStatus as S;
                        let name = u
                            .local
                            .as_ref()
                            .map(|n| String::from_utf8_lossy(n).into_owned())?;
                        match u.status {
                            S::UpToDate | S::FetchHead => None,
                            S::Pruned => Some(crate::receive::RefUpdate {
                                name,
                                old: Some(crate::ObjectId::from_ferabido(u.new)),
                                new: None,
                            }),
                            _ => Some(crate::receive::RefUpdate {
                                name,
                                old: u.old.map(crate::ObjectId::from_ferabido),
                                new: Some(crate::ObjectId::from_ferabido(u.new)),
                            }),
                        }
                    })
                    .collect();
                let mut default_branch = None;
                if let Some(branch) = remote_head_branch(&refs) {
                    let full = format!("refs/heads/{branch}");
                    let head = repo.head()?;
                    let current = head.shorthand().map(|n| n.to_string());
                    if current.as_deref() != Some(branch.as_str())
                        && repo.find_reference(&full).ok().flatten().is_some()
                    {
                        repo.transaction()
                            .symbolic("HEAD", &full)
                            .message("mirror: default branch")
                            .commit()
                            .map_err(|e| GitError::Reference(e.to_string()))?;
                        default_branch = Some(branch);
                    }
                }
                Ok(PullResult {
                    changes,
                    default_branch,
                })
            })
            .await;
        self.executor().evict(key);
        result
    }

    /// Makes `remote` equal to repository `id`: every branch and tag is pushed (forced), what the remote has
    /// beyond that below `refs/heads/` and `refs/tags/` is deleted. A reference the remote refuses to change
    /// is an error naming it.
    ///
    /// # Errors
    /// As [`RepoStorage::import_remote`]; [`GitError::Library`] when the remote rejects references.
    pub async fn push_remote(
        &self,
        id: impl Into<RepoKey>,
        remote: Remote,
        deadline: impl Into<Deadline>,
    ) -> Result<PushResult, GitError> {
        check_remote(&remote)?;
        let key = id.into();
        let path = self.path(key);
        self.executor()
            .run("push_remote", deadline, move |cancel| {
                let repo = open_for_transfer(&path)?;
                if repo.references("refs/")?.next().is_none() {
                    return Ok(PushResult::default());
                }
                let options = ferabido::PushOptions::new()
                    .refspec(HEADS)
                    .refspec(TAGS)
                    .prune(true)
                    .force(true);
                let options = prepare!(options, remote, cancel, None::<&ProgressSink>);
                let outcome = repo
                    .push(&remote.url, options)
                    .map_err(|e| transfer_error("cannot push", &e))?;
                if let Some(reason) = &outcome.unpack_error {
                    let line: String = reason.lines().next().unwrap_or("").chars().take(200).collect();
                    return Err(remote_error(
                        RemoteFailure::Failed,
                        format!("the remote could not unpack: {line}"),
                    ));
                }
                let rejected: Vec<String> = outcome
                    .updates
                    .iter()
                    .filter(|u| u.status.is_rejected())
                    .map(|u| {
                        let why = u
                            .message
                            .as_deref()
                            .and_then(|m| m.lines().next())
                            .unwrap_or("rejected");
                        format!("{}: {}", u.remote, why.chars().take(120).collect::<String>())
                    })
                    .collect();
                if !rejected.is_empty() {
                    let shown: Vec<&str> = rejected.iter().take(3).map(String::as_str).collect();
                    return Err(remote_error(
                        RemoteFailure::Failed,
                        format!(
                            "the remote refused {} reference(s): {}",
                            rejected.len(),
                            shown.join("; ")
                        ),
                    ));
                }
                let up_to_date = outcome
                    .updates
                    .iter()
                    .filter(|u| u.status == ferabido::PushStatus::UpToDate)
                    .count();
                Ok(PushResult {
                    updated: (outcome.updates.len() - up_to_date) as u64,
                    up_to_date: up_to_date as u64,
                })
            })
            .await
    }
}

fn import_into(
    path: &std::path::Path,
    remote: &Remote,
    cancel: &ferabido::Cancel,
    progress: Option<&ProgressSink>,
) -> Result<ImportResult, GitError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| GitError::Init(format!("cannot create the staging directory: {e}")))?;
    }
    let init = ferabido::InitOptions::new()
        .bare(true)
        .initial_branch("main")
        .object_format(ferabido::HashKind::Sha1)
        .ref_format(ferabido::RefFormat::Files)
        .open_options(
            ferabido::OpenOptions::isolated()
                .config_override("http.followRedirects", Some("false"))
                .config_override("http.lowSpeedLimit", Some("1"))
                .config_override("http.lowSpeedTime", Some("15")),
        );
    let repo = ferabido::Repository::init(path, init).map_err(|e| GitError::Init(e.to_string()))?;
    cancel.check().map_err(|_| GitError::Cancelled)?;
    let refs = ls_remote(&repo, remote, cancel)?;
    if refs.is_empty() {
        return Ok(ImportResult {
            default_branch: None,
            empty: true,
            refs: Vec::new(),
        });
    }
    fetch_into(&repo, remote, cancel, progress, false)?;
    let branch = remote_head_branch(&refs).or_else(|| first_branch(&refs));
    if let Some(branch) = &branch {
        repo.transaction()
            .symbolic("HEAD", format!("refs/heads/{branch}"))
            .message("import: default branch")
            .commit()
            .map_err(|e| GitError::Reference(e.to_string()))?;
    }
    let refs = repo
        .references("refs/")?
        .filter_map(|r| {
            let name = String::from_utf8_lossy(&r.name).into_owned();
            (name.starts_with("refs/heads/") || name.starts_with("refs/tags/")).then_some(())?;
            Some(crate::receive::RefUpdate {
                name,
                old: None,
                new: r.id.map(crate::ObjectId::from_ferabido),
            })
        })
        .take(500)
        .collect();
    Ok(ImportResult {
        default_branch: branch,
        empty: false,
        refs,
    })
}

/// How an existing repository is brought in (E18.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdoptMode {
    /// Rename the directory (a copy and a removal across file systems); the source is gone afterwards.
    Move,
    /// Copy the files; the source stays.
    Copy,
    /// Link the files of the source; the source stays and both share the content.
    Hardlink,
}

fn adopt_err(text: impl Into<String>) -> GitError {
    GitError::Library(text.into())
}

fn adopt_stage_blocking(
    source: &std::path::Path,
    to: &std::path::Path,
    mode: AdoptMode,
    data: Option<&std::path::Path>,
    cancel: &ferabido::Cancel,
) -> Result<RepoFacts, GitError> {
    let source = source
        .canonicalize()
        .map_err(|_| adopt_err("the source directory does not exist"))?;
    if let Some(data) = data.and_then(|d| d.canonicalize().ok())
        && source.starts_with(&data)
    {
        return Err(adopt_err(
            "the source lies inside the data directory of the server",
        ));
    }
    if !source.join("HEAD").is_file() || !source.join("objects").is_dir() || !source.join("refs").is_dir() {
        return Err(adopt_err("the source is not a bare repository"));
    }
    if to.symlink_metadata().is_ok() {
        return Err(adopt_err("the staging directory exists"));
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| adopt_err(format!("cannot create the staging directory: {e}")))?;
    }
    // Links inside could point anywhere: refuse them before anything is touched.
    check_tree(&source, cancel)?;
    match mode {
        AdoptMode::Move => {
            if std::fs::rename(&source, to).is_err() {
                copy_tree(&source, to, false, cancel)?;
                std::fs::remove_dir_all(&source).map_err(|e| {
                    adopt_err(format!("the copy is made but the source cannot be removed: {e}"))
                })?;
            }
        }
        AdoptMode::Copy => copy_tree(&source, to, false, cancel)?,
        AdoptMode::Hardlink => copy_tree(&source, to, true, cancel)?,
    }
    let repo = ferabido::Repository::open(to).map_err(|e| {
        let _ = std::fs::remove_dir_all(to);
        adopt_err(format!("the directory is not a usable repository: {e}"))
    })?;
    let head = repo.head()?;
    let counts = repo.count_objects()?;
    Ok(RepoFacts {
        empty: repo.references("refs/")?.next().is_none(),
        head_branch: head.shorthand().map(|n| n.to_string()),
        head_unborn: matches!(head, ferabido::Head::Branch { id: None, .. }),
        size_bytes: counts.loose_size.saturating_add(counts.pack_size),
        object_format: crate::ObjectFormat::from_ferabido(repo.object_format()),
    })
}

fn check_tree(dir: &std::path::Path, cancel: &ferabido::Cancel) -> Result<(), GitError> {
    for entry in
        std::fs::read_dir(dir).map_err(|e| adopt_err(format!("cannot read {}: {e}", dir.display())))?
    {
        cancel.check().map_err(|_| GitError::Cancelled)?;
        let entry = entry.map_err(|e| adopt_err(e.to_string()))?;
        let kind = entry.file_type().map_err(|e| adopt_err(e.to_string()))?;
        if kind.is_symlink() {
            return Err(adopt_err("the repository contains symbolic links"));
        }
        if kind.is_dir() {
            check_tree(&entry.path(), cancel)?;
        }
    }
    Ok(())
}

fn copy_tree(
    from: &std::path::Path,
    to: &std::path::Path,
    link: bool,
    cancel: &ferabido::Cancel,
) -> Result<(), GitError> {
    std::fs::create_dir_all(to).map_err(|e| adopt_err(format!("cannot create {}: {e}", to.display())))?;
    for entry in
        std::fs::read_dir(from).map_err(|e| adopt_err(format!("cannot read {}: {e}", from.display())))?
    {
        cancel.check().map_err(|_| GitError::Cancelled)?;
        let entry = entry.map_err(|e| adopt_err(e.to_string()))?;
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(|e| adopt_err(e.to_string()))?;
        if kind.is_dir() {
            copy_tree(&src, &dst, link, cancel)?;
        } else if link {
            std::fs::hard_link(&src, &dst).map_err(|e| {
                adopt_err(format!(
                    "cannot link {}: {e} (the source must be on the same file system)",
                    src.display()
                ))
            })?;
        } else {
            std::fs::copy(&src, &dst)
                .map_err(|e| adopt_err(format!("cannot copy {}: {e}", src.display())))?;
        }
    }
    Ok(())
}
