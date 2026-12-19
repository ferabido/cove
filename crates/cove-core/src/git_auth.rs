//! Authentication and access decisions for git over HTTP (E06.4). The transport (`cove-transport`) parses
//! the `Authorization` header into [`GitCredentials`] and maps the errors to HTTP; every decision is here.
//!
//! # What is accepted
//!
//! | Credentials | Meaning |
//! |---|---|
//! | none | the anonymous actor: reads public repositories (`require_sign_in` off) |
//! | Basic, user name and password | the password of the user; refused for users with a second factor ([`twofa::password_allowed_for_git`]), who use tokens |
//! | Basic, user name and an access token as the password | the token, like Gitea; the user name may be empty, the placeholder `x-access-token` or `oauth2` (any case), or has to be the token owner's name or e-mail (else refused) |
//! | Basic, a token as the user name and an empty password | the token (some clients put it there) |
//! | `Bearer <token>` | the token; no user name is involved |
//!
//! Tokens are resolved by [`tokens::authenticate_token`], so they are the same tokens as everywhere (expired,
//! revoked and disabled owners are refused). **Audience:** git is served by the instance itself, so tokens
//! bound to no resource and OAuth access tokens issued for the instance (`resource` = the base URL) work; a
//! token bound to the MCP endpoint is refused (RFC 8707, confused deputy). A token needs `read:repository`
//! to fetch and `write:repository` (and not the read-only flag) to push; a restriction to repositories
//! applies. These are decided by [`access`] through the repository access rules.
//!
//! # Refusals ([`access`])
//!
//! | Case | Error | HTTP |
//! |---|---|---|
//! | no credentials, the repository is private, missing, or the instance requires sign-in; or a push | `Unauthenticated` | 401 with challenge, so git prompts |
//! | wrong or expired credentials, a 2FA user's password, a user name that is not the token's owner | `Unauthenticated` | 401 with challenge |
//! | too many failed attempts | `RateLimited` | 429 with `Retry-After` |
//! | credentials fine, private repository without access (or missing, or a token restricted elsewhere) | `NotFound` | 404 |
//! | credentials fine, repository readable, push not allowed (or the token lacks the scope) | `Forbidden` | 403 |
//! | push to an archived repository | `Conflict` | 403 |
//!
//! # Throttling and logging
//!
//! Failed attempts count in the sign-in throttle ([`sessions::throttle`](crate::sessions::throttle)): a
//! password under the (lowercase) login and the client address, a token under the client address only. While
//! blocked nothing is checked. Every failure and block is written to the security log as `auth.sign_in`
//! with `interface = git`; neither the login nor the value is stored.

use std::net::IpAddr;

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::{self, RepoRef, Repository};
use crate::security_log::{self, NewEntry, Outcome, kinds};
use crate::tokens;
use crate::twofa;
use crate::users::{self, Credentials, Password, UserRef};

/// What the client presented, as the transport parsed it.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub enum GitCredentials {
    /// No `Authorization` header.
    #[default]
    None,
    /// `Basic`: the user name and the password (or token) as sent.
    Basic {
        /// The user name; may be empty.
        login: String,
        /// The password or access token; may be empty.
        secret: Password,
    },
    /// `Bearer`: an access token.
    Bearer(Password),
    /// A header that could not be understood (unknown scheme, bad Base64): refused like wrong credentials.
    Malformed,
}

/// What a request wants to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitNeed {
    /// `git-upload-pack`: clone and fetch (needs read of the code).
    Fetch,
    /// `git-receive-pack`: push (needs write of the code).
    Push,
}

/// The result of [`access`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GitAccess {
    /// Who the request acts as.
    pub actor: Actor,
    /// The repository.
    pub repository: Repository,
    /// The request is for the wiki of the repository (`owner/repo.wiki.git`, E17.1), not for its code.
    pub wiki: bool,
}

/// Resolves the credentials to an actor: [`Actor::Anonymous`] for none, the user for a right password, the
/// token actor for a token. See the module documentation.
///
/// Errors: `Unauthenticated` (everything wrong with the credentials, not told apart), `RateLimited`.
pub async fn authenticate(
    ctx: &Ctx,
    credentials: &GitCredentials,
    client: Option<IpAddr>,
) -> Result<Actor, Error> {
    authenticate_for(ctx, "git", credentials, client).await
}

/// [`authenticate`] for another interface that takes the same credentials (the REST API, `interface` =
/// `api`): the rules, the throttle and the security log are the same, the log entry names `interface`.
///
/// Errors: as [`authenticate`].
pub async fn authenticate_for(
    ctx: &Ctx,
    interface: &'static str,
    credentials: &GitCredentials,
    client: Option<IpAddr>,
) -> Result<Actor, Error> {
    match credentials {
        GitCredentials::None => Ok(Actor::Anonymous),
        GitCredentials::Malformed => {
            let throttle = ctx.sign_ins();
            let key = token_key(client);
            if let Err(retry_after) = throttle.check(&key, client, ctx.now()) {
                record(ctx, interface, Outcome::Blocked, "token", None).await;
                return Err(Error::RateLimited { retry_after });
            }
            fail(ctx, interface, &key, client, "malformed", None).await;
            Err(Error::Unauthenticated)
        }
        GitCredentials::Bearer(value) => by_token(ctx, interface, value.expose(), None, client).await,
        GitCredentials::Basic { login, secret } => {
            let (login, secret) = (login.as_str(), secret.expose());
            // The job token of a running Actions task (`actions/checkout` sends it as `x-access-token`) is a
            // token too, though it has its own form.
            if tokens::well_formed(secret) || secret.starts_with(crate::actions::tasks::JOB_TOKEN_PREFIX) {
                let expected = Some(login).filter(|l| !l.is_empty() && !is_token_placeholder(l));
                by_token(ctx, interface, secret, expected, client).await
            } else if secret.is_empty() && tokens::well_formed(login) {
                by_token(ctx, interface, login, None, client).await
            } else {
                by_password(ctx, interface, login, secret, client).await
            }
        }
    }
}

/// Authenticates and decides in one call, for the fetch and push handlers: the actor and the repository, or
/// the error of the table in the module documentation. Authentication comes first, so wrong credentials
/// are `Unauthenticated` for any repository, existing or not.
///
/// Errors: as in the table of the module documentation.
pub async fn access(
    ctx: &Ctx,
    credentials: &GitCredentials,
    client: Option<IpAddr>,
    repo: RepoRef,
    need: GitNeed,
) -> Result<GitAccess, Error> {
    let actor = authenticate(ctx, credentials, client).await?;
    authorize_access(ctx, &actor, repo, need).await
}

/// The access decision for an already authenticated actor, for the code of the repository or, when the
/// name ends in `.wiki`, for its wiki (E17.1: the wiki unit decides, see [`crate::wiki`]).
///
/// Errors: as [`authorize`].
pub async fn authorize_access(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    need: GitNeed,
) -> Result<GitAccess, Error> {
    if let RepoRef::Name { owner, name } = &repo
        && let Some(base) = crate::wiki::wiki_repo_name(name)
    {
        let base = RepoRef::name(owner.clone(), base);
        return match crate::wiki::git_access(ctx, actor, base, need).await {
            Err(Error::NotFound | Error::Forbidden) if matches!(actor, Actor::Anonymous) => {
                Err(Error::Unauthenticated)
            }
            other => other,
        };
    }
    let repository = authorize(ctx, actor, repo, need).await?;
    Ok(GitAccess {
        actor: actor.clone(),
        repository,
        wiki: false,
    })
}

/// The access decision for an already authenticated actor.
///
/// Errors: see the module documentation; an anonymous actor never gets `NotFound` or `Forbidden`: it gets
/// `Unauthenticated`, so that git asks for credentials.
pub async fn authorize(ctx: &Ctx, actor: &Actor, repo: RepoRef, need: GitNeed) -> Result<Repository, Error> {
    match repos::repository_for_git(ctx, actor, repo.clone(), need == GitNeed::Push).await {
        Err(Error::NotFound | Error::Forbidden) if matches!(actor, Actor::Anonymous) => {
            Err(Error::Unauthenticated)
        }
        // A maintainer of a pull request from this fork may push to its head branch (E11.32): the push is let
        // in and the pre-receive hook limits it to that branch.
        Err(Error::Forbidden) if need == GitNeed::Push => {
            let found = repos::repository_for_git(ctx, actor, repo, false).await?;
            if crate::pulls::maintainer_branches(ctx, actor, found.id)
                .await
                .is_ok_and(|branches| !branches.is_empty())
            {
                Ok(found)
            } else {
                Err(Error::Forbidden)
            }
        }
        other => other,
    }
}

/// The user names clients and CI systems put in front of a token (GitHub's and GitLab's conventions): they
/// name nobody, so they are accepted in place of the token owner's name.
fn is_token_placeholder(login: &str) -> bool {
    login.eq_ignore_ascii_case("x-access-token") || login.eq_ignore_ascii_case("oauth2")
}

fn token_key(client: Option<IpAddr>) -> String {
    format!(
        "\u{1}git_token:{}",
        client.map(|c| c.to_string()).unwrap_or_default()
    )
}

async fn by_token(
    ctx: &Ctx,
    interface: &'static str,
    value: &str,
    expected_login: Option<&str>,
    client: Option<IpAddr>,
) -> Result<Actor, Error> {
    let throttle = ctx.sign_ins();
    let key = token_key(client);
    if let Err(retry_after) = throttle.check(&key, client, ctx.now()) {
        record(ctx, interface, Outcome::Blocked, "token", None).await;
        return Err(Error::RateLimited { retry_after });
    }
    let actor = match tokens::authenticate_token(ctx, value).await {
        Ok(actor) => actor,
        Err(Error::Unauthenticated) => {
            fail(ctx, interface, &key, client, "wrong_token", None).await;
            return Err(Error::Unauthenticated);
        }
        Err(other) => return Err(other),
    };
    if let Some(login) = expected_login {
        let owner = cove_store::users::find_login(ctx.store().reader(), &login.to_lowercase())
            .await?
            .map(|found| found.user.id);
        if owner.is_none() || owner != actor.user_id() {
            fail(
                ctx,
                interface,
                &key,
                client,
                "token_user_mismatch",
                actor.user_id(),
            )
            .await;
            return Err(Error::Unauthenticated);
        }
    }
    Ok(actor)
}

async fn by_password(
    ctx: &Ctx,
    interface: &'static str,
    login: &str,
    password: &str,
    client: Option<IpAddr>,
) -> Result<Actor, Error> {
    let account = login.to_lowercase();
    let throttle = ctx.sign_ins();
    if let Err(retry_after) = throttle.check(&account, client, ctx.now()) {
        record(ctx, interface, Outcome::Blocked, "password", None).await;
        return Err(Error::RateLimited { retry_after });
    }
    let credentials = Credentials {
        login: login.to_owned(),
        password: Password::new(password),
    };
    let authenticated = match users::authenticate(ctx, &Actor::Anonymous, credentials).await {
        Ok(authenticated) => authenticated,
        Err(Error::Unauthenticated) => {
            // The local accounts did not accept the password: the password sources (LDAP, SMTP) may. Git
            // over HTTP accepts the directory password like the sign-in form does (as Gitea does); the
            // second-factor rule below applies to such accounts as well.
            let external = crate::auth_sources::password_sign_in(ctx, login, &Password::new(password)).await;
            match external {
                Ok(Some(authenticated)) => authenticated,
                Ok(None) | Err(Error::Conflict { .. } | Error::Forbidden | Error::Unauthenticated) => {
                    fail(ctx, interface, &account, client, "wrong_credentials", None).await;
                    return Err(Error::Unauthenticated);
                }
                Err(other) => return Err(other),
            }
        }
        Err(Error::Forbidden) => {
            fail(ctx, interface, &account, client, "disabled", None).await;
            return Err(Error::Unauthenticated);
        }
        Err(other) => return Err(other),
    };
    let user = authenticated.user.id;
    if !twofa::password_allowed_for_git(ctx, &Actor::System, UserRef::Id(user)).await? {
        // Counted like a wrong password, so the answer is no oracle for the password.
        fail(
            ctx,
            interface,
            &account,
            client,
            "second_factor_requires_token",
            Some(user),
        )
        .await;
        return Err(Error::Unauthenticated);
    }
    throttle.succeeded(&account);
    Ok(authenticated.actor)
}

async fn fail(
    ctx: &Ctx,
    interface: &'static str,
    key: &str,
    client: Option<IpAddr>,
    reason: &str,
    subject: Option<crate::UserId>,
) {
    ctx.sign_ins().failed(key, client, ctx.now());
    record(ctx, interface, Outcome::Failed, reason, subject).await;
}

async fn record(
    ctx: &Ctx,
    interface: &'static str,
    outcome: Outcome,
    reason: &str,
    subject: Option<crate::UserId>,
) {
    record_for(ctx, interface, outcome, reason, subject).await;
}

/// Writes an `auth.sign_in` entry for a git transport (`interface` is `git` for HTTP, `ssh` for SSH).
pub(crate) async fn record_for(
    ctx: &Ctx,
    interface: &str,
    outcome: Outcome,
    reason: &str,
    subject: Option<crate::UserId>,
) {
    let mut entry = NewEntry::new(kinds::SIGN_IN)
        .outcome(outcome)
        .detail("interface", interface);
    entry = match outcome {
        Outcome::Blocked => entry.detail("step", reason),
        _ => entry.detail("reason", reason),
    };
    if let Some(user) = subject {
        entry = entry.subject(user);
    }
    security_log::record(ctx, &Actor::Anonymous, entry).await;
}
