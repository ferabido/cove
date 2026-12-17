//! Git over SSH, the decisions (E06.9): who a key is, and which command a client may run. The SSH server
//! (`cove-transport`) only calls these functions.
//!
//! # Keys
//!
//! [`login`] answers the server's two questions about a key: an *offer* (the client says it has the key)
//! is answered by "is it known" ([`ssh_keys::is_known_fingerprint`]); after the signature was verified the
//! key is authenticated ([`ssh_keys::authenticate_fingerprint`], which records the use). User keys and
//! deploy keys (E05.7: the actor reads, or also pushes, its one repository) are both found.
//!
//! **Throttle:** a refused offer or signature is no failure by itself (agents offer many keys). A
//! connection that tried a key and never signed in is **one** failure ([`connection_ended`]), written to
//! the security log as `auth.sign_in` with `interface = ssh` and counted in the sign-in throttle under the
//! client address (20 free, as for HTTP); a blocked address is refused without a lookup.
//!
//! # Commands
//!
//! [`parse_command`] reads what git sends: `git-upload-pack '<path>'`, `git-receive-pack '<path>'` (also
//! `git upload-pack '<path>'`). The path is shell-quoted by the client (single quotes, `'\''` for a quote,
//! `'\!'` for a bang); a leading `/` and a trailing `.git` are optional and the rest must be exactly
//! `owner/repo` in the characters repository and user names have. Everything else (options, extra
//! arguments, `..`, `~user`, control characters, deeper paths, other commands) is refused with a
//! [`CommandError`]. `git-upload-archive` (`git archive --remote`, E15.3) is accepted like `git-upload-pack` and needs the
//! same access (read). The access decision is [`git_auth::authorize`], the same as for HTTP.

use std::net::IpAddr;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::git_auth::{self, GitAccess, GitNeed};
use crate::repos::RepoRef;
use crate::security_log::Outcome;
use crate::ssh_keys;

/// The SHA-256 fingerprint (`SHA256:...`) of a public key line (`ssh-ed25519 AAAA...`, a comment is
/// ignored); `None` when it is no acceptable key (E06.12: the external OpenSSH mode).
pub fn key_fingerprint(line: &str) -> Option<String> {
    crate::ssh_keys::fingerprint_of_line(line)
}

/// Which pack program the client asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitService {
    /// `git-upload-pack`: clone and fetch.
    UploadPack,
    /// `git-receive-pack`: push.
    ReceivePack,
    /// `git-upload-archive`: `git archive --remote` (E15.3); served by [`crate::archives`].
    UploadArchive,
    /// `git-lfs-authenticate <path> <download|upload>` (E19.2): hands out the bearer token of the LFS HTTP
    /// API; see [`crate::lfs::authenticate`].
    LfsAuthenticate,
}

impl GitService {
    /// What the service needs on the repository (for [`GitService::LfsAuthenticate`] see
    /// [`GitCommand::need`], which knows the operation).
    pub fn need(self) -> GitNeed {
        match self {
            GitService::UploadPack | GitService::UploadArchive | GitService::LfsAuthenticate => {
                GitNeed::Fetch
            }
            GitService::ReceivePack => GitNeed::Push,
        }
    }
}

/// A parsed git command of an SSH client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitCommand {
    /// The pack program.
    pub service: GitService,
    /// The owner (user or organization) as written.
    pub owner: String,
    /// The repository name as written, without `.git`.
    pub repo: String,
    /// The operation of `git-lfs-authenticate`.
    pub lfs_operation: Option<crate::lfs::Operation>,
}

impl GitCommand {
    /// What the command needs on the repository.
    pub fn need(&self) -> GitNeed {
        match self.lfs_operation {
            Some(operation) => operation.need(),
            None => self.service.need(),
        }
    }
}

/// Why a command is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandError {
    /// A command that is not one of the two pack programs (or a malformed command line).
    Unsupported,
    /// The path is not `owner/repo`.
    BadPath,
}

/// The outcome of a key: the actor and the user's name.
#[derive(Clone, Debug)]
pub struct KeyLogin {
    /// The key owner.
    pub actor: Actor,
    /// The owner's user name, for the greeting.
    pub name: String,
}

fn throttle_key(client: Option<IpAddr>) -> String {
    format!(
        "\u{1}ssh_key:{}",
        client.map(|c| c.to_string()).unwrap_or_default()
    )
}

/// Resolves a key (`SHA256:...`) to its owner: a user key to the user, a deploy key (E05.7) to the actor
/// bound to its repository. `verified` is false while the client only offers the key and true once its
/// signature was checked. `None` refuses the key (unknown, disabled owner, blocked address, or a failure of
/// the service, which is logged).
///
/// A refused key is **not** a failure for the sign-in throttle: clients that carry many keys (an agent)
/// offer them one after the other, and an offer proves nothing. The throttle counts a connection that
/// tried and never signed in, once ([`connection_ended`]). A blocked address is refused without a lookup.
pub async fn login(ctx: &Ctx, fingerprint: &str, verified: bool, client: Option<IpAddr>) -> Option<KeyLogin> {
    crate::client::with_client_address(client, login_inner(ctx, fingerprint, verified, client)).await
}

async fn login_inner(
    ctx: &Ctx,
    fingerprint: &str,
    verified: bool,
    client: Option<IpAddr>,
) -> Option<KeyLogin> {
    let throttle = ctx.sign_ins();
    let key = throttle_key(client);
    if let Err(_retry_after) = throttle.check(&key, client, ctx.now()) {
        git_auth::record_for(ctx, "ssh", Outcome::Blocked, "key", None).await;
        return None;
    }
    match find_key(ctx, fingerprint, verified).await {
        Ok(Some(login)) => Some(login),
        Ok(None) => None,
        Err(error) => {
            tracing::error!(%error, "cannot look up an SSH key");
            None
        }
    }
}

/// The user key, else the deploy key, with this fingerprint. An offer only asks whether it is known.
async fn find_key(ctx: &Ctx, fingerprint: &str, verified: bool) -> Result<Option<KeyLogin>, Error> {
    if !verified {
        // Only the offer: the owner is not needed yet.
        let known = ssh_keys::is_known_fingerprint(ctx, fingerprint).await?
            || ssh_keys::is_known_deploy_fingerprint(ctx, fingerprint).await?;
        return Ok(known.then(|| KeyLogin {
            actor: Actor::Anonymous,
            name: String::new(),
        }));
    }
    match ssh_keys::authenticate_fingerprint(ctx, fingerprint).await {
        Ok(actor) => {
            let name = match actor.user_id() {
                Some(id) => cove_store::users::get(ctx.store().reader(), id)
                    .await
                    .ok()
                    .flatten()
                    .map(|row| row.name)
                    .unwrap_or_default(),
                None => String::new(),
            };
            return Ok(Some(KeyLogin { actor, name }));
        }
        Err(Error::Unauthenticated) => {}
        Err(other) => return Err(other),
    }
    match ssh_keys::authenticate_deploy_fingerprint(ctx, fingerprint).await {
        Ok((actor, title)) => Ok(Some(KeyLogin {
            actor,
            name: format!("deploy key {title}"),
        })),
        Err(Error::Unauthenticated) => Ok(None),
        Err(other) => Err(other),
    }
}

/// A connection ended. `attempted`: the client offered or presented a key; `signed_in`: one was accepted.
/// A connection that tried and never signed in counts as one failure in the sign-in throttle (20 free per
/// address, as for HTTP) and is written to the security log as `auth.sign_in` (`failed`, `no_key_accepted`);
/// connections that only connect, and those that sign in, count for nothing.
pub async fn connection_ended(ctx: &Ctx, client: Option<IpAddr>, attempted: bool, signed_in: bool) {
    if !attempted || signed_in {
        return;
    }
    crate::client::with_client_address(client, async {
        let key = throttle_key(client);
        ctx.sign_ins().failed(&key, client, ctx.now());
        git_auth::record_for(ctx, "ssh", Outcome::Failed, "no_key_accepted", None).await;
    })
    .await;
}

/// The access decision for a key's actor: [`git_auth::authorize`], so SSH and HTTP never differ. The key
/// owner is never anonymous, so the answers are `NotFound` (private or missing), `Forbidden` (readable but
/// no write access) and `Conflict` (push to an archived repository).
pub async fn authorize(ctx: &Ctx, actor: &Actor, command: &GitCommand) -> Result<GitAccess, Error> {
    git_auth::authorize_access(
        ctx,
        actor,
        RepoRef::name(command.owner.clone(), command.repo.clone()),
        command.need(),
    )
    .await
}

/// The longest owner or repository name accepted.
const NAME_MAX: usize = 255;

/// Reads the command line of an `exec` request. See the module documentation.
pub fn parse_command(line: &str) -> Result<GitCommand, CommandError> {
    let words = split_words(line).ok_or(CommandError::Unsupported)?;
    let mut words = words.iter().map(String::as_str);
    let program = words.next().ok_or(CommandError::Unsupported)?;
    let program = if program == "git" {
        // `git upload-pack '<path>'`: the sub-command is the second word.
        match words.next().ok_or(CommandError::Unsupported)? {
            "upload-pack" => "git-upload-pack",
            "receive-pack" => "git-receive-pack",
            "upload-archive" => "git-upload-archive",
            _ => return Err(CommandError::Unsupported),
        }
    } else {
        program
    };
    let service = match program {
        "git-upload-pack" => GitService::UploadPack,
        "git-receive-pack" => GitService::ReceivePack,
        "git-upload-archive" => GitService::UploadArchive,
        "git-lfs-authenticate" => GitService::LfsAuthenticate,
        _ => return Err(CommandError::Unsupported),
    };
    let path = words.next().ok_or(CommandError::BadPath)?;
    let mut lfs_operation = None;
    if service == GitService::LfsAuthenticate {
        lfs_operation = Some(
            words
                .next()
                .and_then(crate::lfs::Operation::parse)
                .ok_or(CommandError::BadPath)?,
        );
    }
    if words.next().is_some() {
        // Options and further arguments (`--stateless-rpc`, a second path) are never accepted.
        return Err(CommandError::BadPath);
    }
    let (owner, repo) = parse_path(path)?;
    Ok(GitCommand {
        service,
        owner,
        repo,
        lfs_operation,
    })
}

/// Splits a command line like a POSIX shell does for what git produces: words separated by blanks, single
/// quotes keep everything, a backslash outside quotes escapes the next character. Double quotes, `$`,
/// backticks, `;`, `|`, `&`, `<`, `>`, parentheses and control characters make the line unusable (`None`):
/// no shell ever runs, so none of them can be meant.
fn split_words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c.is_control() && c != '\t' {
            return None;
        }
        match c {
            ' ' | '\t' => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        q if q.is_control() => return None,
                        q => current.push(q),
                    }
                }
            }
            '\\' => {
                started = true;
                let escaped = chars.next()?;
                if escaped.is_control() {
                    return None;
                }
                current.push(escaped);
            }
            '"' | '$' | '`' | ';' | '|' | '&' | '<' | '>' | '(' | ')' | '*' | '?' | '{' | '}' => {
                return None;
            }
            c => {
                started = true;
                current.push(c);
            }
        }
    }
    if started {
        words.push(current);
    }
    Some(words)
}

fn parse_path(path: &str) -> Result<(String, String), CommandError> {
    if path.starts_with('-') {
        return Err(CommandError::BadPath);
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/').ok_or(CommandError::BadPath)?;
    if !valid_segment(owner) || !valid_segment(repo) {
        return Err(CommandError::BadPath);
    }
    Ok((owner.to_owned(), repo.to_owned()))
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= NAME_MAX
        && !segment.starts_with(['-', '.'])
        && !segment.contains("..")
        && !segment.ends_with(".git")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(line: &str) -> (GitService, String, String) {
        let c = parse_command(line).unwrap_or_else(|e| panic!("{line}: {e:?}"));
        (c.service, c.owner, c.repo)
    }

    #[test]
    fn git_commands_are_parsed() {
        let up = GitService::UploadPack;
        let rp = GitService::ReceivePack;
        assert_eq!(
            ok("git-upload-pack 'alice/proj.git'"),
            (up, "alice".into(), "proj".into())
        );
        assert_eq!(
            ok("git-upload-pack '/alice/proj'"),
            (up, "alice".into(), "proj".into())
        );
        assert_eq!(
            ok("git-receive-pack '/alice/proj.git'"),
            (rp, "alice".into(), "proj".into())
        );
        assert_eq!(
            ok("git upload-pack 'alice/proj.git'"),
            (up, "alice".into(), "proj".into())
        );
        assert_eq!(
            ok("git receive-pack alice/proj"),
            (rp, "alice".into(), "proj".into())
        );
        assert_eq!(
            ok("  git-upload-pack   'alice/a.b_c-d'  "),
            (up, "alice".into(), "a.b_c-d".into())
        );
        // The quoting of git: a quote in a word is `'\''`; the pieces join into one word (and the name is bad).
        assert!(parse_command("git-upload-pack 'ali'\\''ce/x'").is_err());
        assert_eq!(ok("git-upload-pack 'ali'\\c'e/x'").1, "alice");
    }

    #[test]
    fn what_is_not_owner_slash_repo_is_refused() {
        for line in [
            "git-upload-pack 'alice'",
            "git-upload-pack 'alice/proj/extra'",
            "git-upload-pack '/'",
            "git-upload-pack ''",
            "git-upload-pack '../etc/passwd'",
            "git-upload-pack 'alice/../bob/x'",
            "git-upload-pack '/alice/..'",
            "git-upload-pack 'alice/.hidden'",
            "git-upload-pack '~alice/proj'",
            "git-upload-pack '~/proj'",
            "git-upload-pack '//alice/proj'",
            "git-upload-pack 'alice//proj'",
            "git-upload-pack 'alice/proj/'",
            "git-upload-pack '--help'",
            "git-upload-pack '--upload-pack=x' 'alice/proj'",
            "git-upload-pack --strict 'alice/proj'",
            "git-upload-pack 'alice/proj' 'bob/x'",
            "git-upload-pack 'alice/proj' --advertise-refs",
            "git-upload-pack 'alice/pr oj'",
            "git-upload-pack 'alice/proj\\x'",
            "git-upload-pack 'alice\\0/proj'",
            "git-upload-pack alice/proj;id",
            "git-upload-pack $(id)",
            "git-upload-pack \"alice/proj\"",
            "git-upload-pack",
            "git-upload-pack 'alice/proj.git.git'",
        ] {
            assert!(parse_command(line).is_err(), "{line}");
        }
        assert!(parse_command("git-upload-pack 'alice/pro\0j'").is_err());
        assert!(parse_command("git-upload-pack 'alice/pro\nj'").is_err());
    }

    #[test]
    fn git_lfs_authenticate_names_a_repository_and_an_operation() {
        let c = parse_command("git-lfs-authenticate 'alice/proj.git' upload").unwrap();
        assert_eq!(c.service, GitService::LfsAuthenticate);
        assert_eq!(c.need(), GitNeed::Push);
        let c = parse_command("git-lfs-authenticate alice/proj download").unwrap();
        assert_eq!(c.need(), GitNeed::Fetch);
        for line in [
            "git-lfs-authenticate 'alice/proj'",
            "git-lfs-authenticate 'alice/proj' delete",
            "git-lfs-authenticate 'alice/proj' upload extra",
            "git-lfs-authenticate '../x/y' upload",
        ] {
            assert!(parse_command(line).is_err(), "{line}");
        }
    }

    #[test]
    fn other_commands_are_refused_and_the_archive_is_a_service() {
        assert_eq!(ok("git-upload-archive 'alice/proj'").0, GitService::UploadArchive);
        assert_eq!(ok("git upload-archive 'alice/proj'").0, GitService::UploadArchive);
        for line in [
            "ls",
            "sh -c id",
            "git",
            "git status",
            "/usr/bin/git-upload-pack 'alice/proj'",
            "scp -t x",
            "",
        ] {
            assert_eq!(parse_command(line), Err(CommandError::Unsupported), "{line}");
        }
    }
}
