//! Git over SSH, the decisions (E06.9): who a key is, and which command a client may run. The SSH server
//! (`cove-transport`) only calls these functions.
//!
//! # Keys
//!
//! [`login`] answers the server's two questions about a key: an *offer* (the client says it has the key)
//! is answered by "is it known" ([`ssh_keys::is_known_fingerprint`]); after the signature was verified the
//! key is authenticated ([`ssh_keys::authenticate_fingerprint`], which records the use). Deploy keys (E05.7)
//! are looked up when no user key matches. Failures are
//! written to the security log as `auth.sign_in` with `interface = ssh` and counted in the sign-in
//! throttle under the client address; a blocked address is refused without a lookup.
//!
//! # Commands
//!
//! [`parse_command`] reads what git sends: `git-upload-pack '<path>'`, `git-receive-pack '<path>'` (also
//! `git upload-pack '<path>'`). The path is shell-quoted by the client (single quotes, `'\''` for a quote,
//! `'\!'` for a bang); a leading `/` and a trailing `.git` are optional and the rest must be exactly
//! `owner/repo` in the characters repository and user names have. Everything else (options, extra
//! arguments, `..`, `~user`, control characters, deeper paths, other commands) is refused with a
//! [`CommandError`]. `git-upload-archive` is its own refusal ([`CommandError::Archive`]; it comes with
//! E15.3). The access decision is [`git_auth::authorize`], the same as for HTTP.

use std::net::IpAddr;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::git_auth::{self, GitAccess, GitNeed};
use crate::repos::RepoRef;
use crate::security_log::Outcome;
use crate::ssh_keys;

/// Which pack program the client asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitService {
    /// `git-upload-pack`: clone and fetch.
    UploadPack,
    /// `git-receive-pack`: push.
    ReceivePack,
}

impl GitService {
    /// What the service needs on the repository.
    pub fn need(self) -> GitNeed {
        match self {
            GitService::UploadPack => GitNeed::Fetch,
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
}

/// Why a command is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CommandError {
    /// `git-upload-archive` (E15.3).
    Archive,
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

/// Resolves a key (`SHA256:...`) to its owner. `verified` is false while the client only offers the key
/// and true once its signature was checked. `None` refuses the key (unknown, disabled owner, blocked
/// address, or a failure of the service, which is logged).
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
    let mut deploy_name = None;
    let found = if verified {
        match ssh_keys::authenticate_fingerprint(ctx, fingerprint).await {
            Ok(actor) => Ok(Some(actor)),
            Err(Error::Unauthenticated) => {
                // Not a user key: a deploy key (E05.7) bound to one repository.
                match ssh_keys::authenticate_deploy_fingerprint(ctx, fingerprint).await {
                    Ok((actor, title)) => {
                        deploy_name = Some(format!("deploy key {title}"));
                        Ok(Some(actor))
                    }
                    Err(Error::Unauthenticated) => Ok(None),
                    Err(other) => Err(other),
                }
            }
            Err(other) => Err(other),
        }
    } else {
        match ssh_keys::is_known_fingerprint(ctx, fingerprint).await {
            Ok(true) => Ok(Some(Actor::Anonymous)),
            Ok(false) => match ssh_keys::is_known_deploy_fingerprint(ctx, fingerprint).await {
                Ok(true) => Ok(Some(Actor::Anonymous)),
                Ok(false) => Ok(None),
                Err(other) => Err(other),
            },
            Err(other) => Err(other),
        }
    };
    let actor = match found {
        Ok(Some(actor)) => actor,
        Ok(None) => {
            throttle.failed(&key, client, ctx.now());
            let reason = if verified { "key_gone" } else { "unknown_key" };
            git_auth::record_for(ctx, "ssh", Outcome::Failed, reason, None).await;
            return None;
        }
        Err(error) => {
            tracing::error!(%error, "cannot look up an SSH key");
            return None;
        }
    };
    if !verified {
        // Only the offer: the owner is not needed yet.
        return Some(KeyLogin {
            actor,
            name: String::new(),
        });
    }
    if let Some(name) = deploy_name {
        return Some(KeyLogin { actor, name });
    }
    let name = match actor.user_id() {
        Some(id) => cove_store::users::get(ctx.store().reader(), id)
            .await
            .ok()
            .flatten()
            .map(|row| row.name)
            .unwrap_or_default(),
        None => String::new(),
    };
    Some(KeyLogin { actor, name })
}

/// The access decision for a key's actor: [`git_auth::authorize`], so SSH and HTTP never differ. The key
/// owner is never anonymous, so the answers are `NotFound` (private or missing), `Forbidden` (readable but
/// no write access) and `Conflict` (push to an archived repository).
pub async fn authorize(ctx: &Ctx, actor: &Actor, command: &GitCommand) -> Result<GitAccess, Error> {
    let repository = git_auth::authorize(
        ctx,
        actor,
        RepoRef::name(command.owner.clone(), command.repo.clone()),
        command.service.need(),
    )
    .await?;
    Ok(GitAccess {
        actor: actor.clone(),
        repository,
    })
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
        "git-upload-archive" => return Err(CommandError::Archive),
        _ => return Err(CommandError::Unsupported),
    };
    let path = words.next().ok_or(CommandError::BadPath)?;
    if words.next().is_some() {
        // Options and further arguments (`--stateless-rpc`, a second path) are never accepted.
        return Err(CommandError::BadPath);
    }
    let (owner, repo) = parse_path(path)?;
    Ok(GitCommand { service, owner, repo })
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
    fn other_commands_are_refused_and_the_archive_has_its_own_answer() {
        assert_eq!(
            parse_command("git-upload-archive 'alice/proj'"),
            Err(CommandError::Archive)
        );
        assert_eq!(
            parse_command("git upload-archive 'alice/proj'"),
            Err(CommandError::Archive)
        );
        for line in [
            "ls",
            "sh -c id",
            "git",
            "git status",
            "git-lfs-authenticate 'alice/proj' download",
            "/usr/bin/git-upload-pack 'alice/proj'",
            "scp -t x",
            "",
        ] {
            assert_eq!(parse_command(line), Err(CommandError::Unsupported), "{line}");
        }
    }
}
