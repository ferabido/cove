//! Short-lived bearer tokens for LFS (E19.1, E19.2). The batch response carries one in the header of every
//! action, `git-lfs-authenticate` over SSH hands one out. A token names the actor who asked, the repository
//! and the operation; it is kept in memory only (a restart ends them, the client asks again) and only as
//! the hash of its value.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

use sha2::{Digest, Sha256};

use super::{Operation, policy, require_enabled};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::git_auth::{self, GitAccess, GitCredentials, GitNeed};
use crate::repos::RepoRef;
use cove_store::ids::RepoId;

/// What every LFS token value starts with; the transport hands such bearer tokens to [`access`].
pub const TOKEN_PREFIX: &str = "lfs_";

struct Entry {
    actor: Actor,
    repository: RepoId,
    operation: Operation,
    expires: Instant,
}

/// The tokens that are alive.
#[derive(Default)]
pub(crate) struct TokenTable {
    entries: Mutex<HashMap<[u8; 32], Entry>>,
}

fn hash(value: &str) -> [u8; 32] {
    Sha256::digest(value.as_bytes()).into()
}

/// A token as handed to a client.
#[derive(Clone, Debug)]
pub struct IssuedToken {
    /// The value for `Authorization: Bearer <value>`.
    pub value: String,
    /// Its lifetime in seconds.
    pub expires_in: u64,
}

/// Issues a token for what `access` was granted on. The operation is what the client asked for; an upload
/// token also serves downloads.
///
/// Errors: `Conflict` [`lfs_codes::DISABLED`](super::lfs_codes::DISABLED); `Internal` without a random
/// source.
pub fn issue_token(ctx: &Ctx, access: &GitAccess, operation: Operation) -> Result<IssuedToken, Error> {
    require_enabled(ctx)?;
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no random bytes for an LFS token");
        Error::Internal
    })?;
    let value = format!(
        "{TOKEN_PREFIX}{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    let ttl = policy(ctx).token_ttl;
    let now = Instant::now();
    let mut entries = ctx
        .files()
        .lfs()
        .tokens
        .entries
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    entries.retain(|_, entry| entry.expires > now);
    entries.insert(
        hash(&value),
        Entry {
            actor: access.actor.clone(),
            repository: access.repository.id,
            operation,
            expires: now + ttl,
        },
    );
    Ok(IssuedToken {
        value,
        expires_in: ttl.as_secs(),
    })
}

/// Authenticates an LFS request and decides its access: the credentials of git (see [`git_auth`]) or an LFS
/// bearer token. A token is valid for the repository and the operation it was issued for, until it expires;
/// the repository access is decided again with the actor behind it. Anything wrong with a token is
/// `Unauthenticated`, so the client asks for credentials.
///
/// Errors: as [`git_auth::access`]; `Conflict` [`lfs_codes::DISABLED`](super::lfs_codes::DISABLED).
pub async fn access(
    ctx: &Ctx,
    credentials: &GitCredentials,
    client: Option<IpAddr>,
    repo: RepoRef,
    need: GitNeed,
) -> Result<GitAccess, Error> {
    require_enabled(ctx)?;
    if let GitCredentials::Bearer(value) = credentials
        && value.expose().starts_with(TOKEN_PREFIX)
    {
        let found = {
            let mut entries = ctx
                .files()
                .lfs()
                .tokens
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let key = hash(value.expose());
            match entries.get(&key) {
                Some(entry) if entry.expires > Instant::now() => {
                    Some((entry.actor.clone(), entry.repository, entry.operation))
                }
                Some(_) => {
                    entries.remove(&key);
                    None
                }
                None => None,
            }
        };
        let Some((actor, repository, operation)) = found else {
            return Err(Error::Unauthenticated);
        };
        if need == GitNeed::Push && operation != Operation::Upload {
            return Err(Error::Unauthenticated);
        }
        let granted = git_auth::authorize(ctx, &actor, repo, need).await?;
        if granted.id != repository {
            return Err(Error::Unauthenticated);
        }
        return Ok(GitAccess {
            actor,
            repository: granted,
            wiki: false,
        });
    }
    git_auth::access(ctx, credentials, client, repo, need).await
}

/// What `git-lfs-authenticate` answers: where the LFS API is and how to authenticate to it.
#[derive(Clone, Debug)]
pub struct SshAuthentication {
    /// The URL of the LFS API of the repository (`.../<owner>/<repo>.git/info/lfs`).
    pub href: String,
    /// The token for `Authorization: Bearer <value>`.
    pub token: IssuedToken,
}

/// The answer to `git-lfs-authenticate <repository> <operation>` over SSH (E19.2): a short-lived token for
/// what `access` was granted on. The SSH key already authenticated the user; the token carries that to the
/// HTTP API.
///
/// Errors: `Conflict` [`lfs_codes::DISABLED`](super::lfs_codes::DISABLED).
pub fn authenticate(ctx: &Ctx, access: &GitAccess, operation: Operation) -> Result<SshAuthentication, Error> {
    let token = issue_token(ctx, access, operation)?;
    Ok(SshAuthentication {
        href: format!(
            "{}/{}/{}.git/info/lfs",
            ctx.base_url(),
            access.repository.owner.name,
            access.repository.name
        ),
        token,
    })
}
