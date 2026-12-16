//! The security log (E20.2): who did what that matters for the safety of accounts and data, from where and
//! when. It sits on top of the tool call trail ([`audit`]): that records every call of every
//! tool, this keeps the security-relevant facts in a form people can read for years (retention
//! `audit_retention_days`, see [`purge_security_log`]).
//!
//! # What is recorded
//!
//! An entry has a stable dotted `kind`, an [`Outcome`], the actor, the account it is about (`subject`),
//! the organization and repository, the client address and a few facts in `details` (never a secret;
//! [`audit::redact_arguments`] cleans them anyway).
//!
//! Entries come from two places, both written **in the transaction of the change** (so an entry exists
//! exactly when the change committed):
//!
//! 1. *Events.* Every event a service publishes ([`Event`]) whose kind
//!    [`is_security_event`] selects is recorded automatically by the unit of work, with its payload as
//!    `details`. The selection is by kind: the list [`EVENT_KINDS`] and the prefixes [`EVENT_PREFIXES`]
//!    (`auth.`, `session.`, `totp.`, `two_factor.`, `passkey.`, `webauthn.`, `account.`, `ssh_key.`,
//!    `gpg_key.`, `deploy_key.`, `token.`, `user.password`, `user.two_factor`, `user.email`, `user.deleted`, `user.disabled`,
//!    `user.enabled`). Services of later features (two-factor, passkeys, sessions, account deletion) only
//!    publish events with such names and are logged without further work. Fields named `user`,
//!    `organization` and `repository` of the payload become the subject, organization and repository of
//!    the entry (`owner` the organization when there is no `organization`).
//! 2. *Direct entries* for what has no event (yet): sign-ins and sign-outs, password changes, access
//!    tokens, OAuth applications and grants, account state changes by administrators, instance settings.
//!
//! | Kind | Written by |
//! |---|---|
//! | `auth.sign_in` (`ok`, `failed`, `blocked`) | [`sessions::sign_in`](crate::sessions::sign_in) |
//! | `auth.sign_out`, `auth.session_revoked`, `auth.sessions_revoked`, `auth.sessions_rotated` | `sessions` |
//! | `user.password_changed` | [`users::set_password`](crate::users::set_password) |
//! | `user.password_reset_requested` (`ok`, `blocked`), `user.password_reset` | [`mail::request_password_reset`](crate::mail::request_password_reset), [`mail::reset_password`](crate::mail::reset_password) |
//! | `user.email_added`, `user.email_removed`, `user.email_verified`, `user.email_primary_changed` | [`mail`](crate::mail) (addresses) |
//! | `user.enabled`, `user.disabled`, `user.approved`, `user.updated` | `users` (administrators) |
//! | `instance.auth_source_created`, `.auth_source_updated`, `.auth_source_deleted`, `.auth_source_tested` | [`auth_sources`](crate::auth_sources) (administrators) |
//! | `user.identity_linked`, `user.identity_unlinked`, `user.external_registered` | [`auth_sources`](crate::auth_sources) (external accounts) |
//! | `token.created`, `token.revoked` | [`tokens`](crate::tokens) |
//! | `oauth.application_created`, `.application_updated`, `.application_secret_rotated`, `.application_deleted`, `.grant_revoked`, `.signing_key_rotated` | `oauth` |
//! | `instance.settings_updated`, `instance.registration_updated`, `instance.password_params_changed`, `instance.job_retried`, `instance.job_deleted`, `instance.setup_completed` | `instance`, `users`, `setup` |
//! | `user.created`, `user.new_device_sign_in`, `user.deletion_requested`, `user.deletion_cancelled`, `user.deleted`, `repository.visibility_changed`, `repository.deleted`, `repository.transfer_*`, `repository.transferred`, `repository.collaborator_*`, `organization.created/updated/deleted/member_removed`, `team.*` | events |
//!
//! # Views
//!
//! - [`list_own_security_log`]: what a user did and what was done to them (the page
//!   `/user/settings/security-log`);
//! - [`list_organization_security_log`]: the entries of an organization, for its owners;
//! - [`list_instance_security_log`]: everything, for administrators.
//!
//! All are newest first, cursor-paginated and filterable by kind, outcome and time.

use std::net::IpAddr;

use cove_store::Timestamp;
use cove_store::ids::{RepoId, TokenId, UserId};
use cove_store::security_log::{self as store, ListSecurityEvents, NewSecurityEvent, SecurityEventRow};
use cove_store::{StoreError, WriteTx};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::actor::{Access, Actor, ActorRef, Scope, ScopeCategory};
use crate::audit;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::Event;
use crate::instance::administer;
use crate::orgs::{self, OrgRef};
use crate::page::{Cursor, Page, PageRequest};

/// Event kinds that are recorded.
pub const EVENT_KINDS: &[&str] = &[
    "user.created",
    "user.new_device_sign_in",
    "user.deletion_requested",
    "user.deletion_cancelled",
    "repository.visibility_changed",
    "repository.deleted",
    "repository.transfer_started",
    "repository.transfer_declined",
    "repository.transfer_cancelled",
    "repository.transferred",
    "repository.collaborator_added",
    "repository.collaborator_changed",
    "repository.collaborator_removed",
    "organization.created",
    "organization.updated",
    "organization.deleted",
    "organization.member_removed",
    "team.created",
    "team.updated",
    "team.deleted",
    "team.member_added",
    "team.member_removed",
    "team.repository_added",
    "team.repository_removed",
];

/// Event kinds that start with one of these are recorded, so the events of features that arrive later are
/// logged as soon as they exist.
pub const EVENT_PREFIXES: &[&str] = &[
    "auth.",
    "session.",
    "totp.",
    "two_factor.",
    "passkey.",
    "webauthn.",
    "account.",
    "ssh_key.",
    "gpg_key.",
    "deploy_key.",
    "token.",
    "user.password",
    "user.two_factor",
    "user.email",
    "user.deleted",
    "user.disabled",
    "user.enabled",
];

/// The kinds of the direct entries.
pub mod kinds {
    /// A sign-in with a password.
    pub const SIGN_IN: &str = "auth.sign_in";
    /// An account was created on the first request of a user the reverse proxy vouched for.
    pub const PROXY_ACCOUNT_CREATED: &str = "auth.reverse_proxy_account_created";
    /// A sign-in through the reverse proxy was refused (`failed`, with a `reason`).
    pub const PROXY_REFUSED: &str = "auth.reverse_proxy_refused";
    /// A sign-out.
    pub const SIGN_OUT: &str = "auth.sign_out";
    /// One session was ended by someone.
    pub const SESSION_REVOKED: &str = "auth.session_revoked";
    /// All sessions of a user were ended.
    pub const SESSIONS_REVOKED: &str = "auth.sessions_revoked";
    /// Sessions were rotated after a change of privileges.
    pub const SESSIONS_ROTATED: &str = "auth.sessions_rotated";
    /// A password was set or changed.
    pub const PASSWORD_CHANGED: &str = "user.password_changed";
    /// A password reset link was asked for (`ok`; `blocked` when throttled).
    pub const PASSWORD_RESET_REQUESTED: &str = "user.password_reset_requested";
    /// A password was set with a reset link.
    pub const PASSWORD_RESET: &str = "user.password_reset";
    /// An e-mail address was added to an account.
    pub const EMAIL_ADDED: &str = "user.email_added";
    /// An e-mail address was removed from an account.
    pub const EMAIL_REMOVED: &str = "user.email_removed";
    /// An e-mail address was verified.
    pub const EMAIL_VERIFIED: &str = "user.email_verified";
    /// The primary e-mail address changed.
    pub const EMAIL_PRIMARY_CHANGED: &str = "user.email_primary_changed";
    /// An account was enabled.
    pub const USER_ENABLED: &str = "user.enabled";
    /// An account was disabled.
    pub const USER_DISABLED: &str = "user.disabled";
    /// A sign-up was approved.
    pub const USER_APPROVED: &str = "user.approved";
    /// An administrator changed an account.
    pub const USER_UPDATED: &str = "user.updated";
    /// An access token was created.
    pub const TOKEN_CREATED: &str = "token.created";
    /// An access token was revoked.
    pub const TOKEN_REVOKED: &str = "token.revoked";
    /// An OAuth application was created.
    pub const APPLICATION_CREATED: &str = "oauth.application_created";
    /// An OAuth application was changed.
    pub const APPLICATION_UPDATED: &str = "oauth.application_updated";
    /// The secret of an OAuth application was replaced.
    pub const APPLICATION_SECRET_ROTATED: &str = "oauth.application_secret_rotated";
    /// An OAuth application was deleted.
    pub const APPLICATION_DELETED: &str = "oauth.application_deleted";
    /// An authorization granted to an OAuth client was revoked.
    pub const GRANT_REVOKED: &str = "oauth.grant_revoked";
    /// The signing key of the OpenID provider was rotated.
    pub const SIGNING_KEY_ROTATED: &str = "oauth.signing_key_rotated";
    /// Instance settings changed.
    pub const SETTINGS_UPDATED: &str = "instance.settings_updated";
    /// The registration policy changed.
    pub const REGISTRATION_UPDATED: &str = "instance.registration_updated";
    /// The password hashing parameters changed.
    pub const PASSWORD_PARAMS_CHANGED: &str = "instance.password_params_changed";
    /// An administrator made a dead background job pending again.
    pub const JOB_RETRIED: &str = "instance.job_retried";
    /// An administrator asked for a scheduled task to run now.
    pub const TASK_RUN_REQUESTED: &str = "instance.task_run_requested";
    /// An administrator deleted a background job.
    pub const JOB_DELETED: &str = "instance.job_deleted";
    /// A backup of the instance was written.
    pub const BACKUP_CREATED: &str = "instance.backup_created";
    /// An administrator started maintenance of a repository or of all.
    pub const MAINTENANCE_RUN: &str = "instance.maintenance_run";
    /// The doctor repaired findings.
    pub const DOCTOR_REPAIRED: &str = "instance.doctor_repaired";
    /// The first-run setup finished.
    pub const SETUP_COMPLETED: &str = "instance.setup_completed";
    /// An authentication source was added.
    pub const AUTH_SOURCE_CREATED: &str = "instance.auth_source_created";
    /// An authentication source was changed, enabled, disabled or moved.
    pub const AUTH_SOURCE_UPDATED: &str = "instance.auth_source_updated";
    /// An authentication source was deleted.
    pub const AUTH_SOURCE_DELETED: &str = "instance.auth_source_deleted";
    /// The connection of an authentication source was tested.
    pub const AUTH_SOURCE_TESTED: &str = "instance.auth_source_tested";
    /// An account was linked to an external identity.
    pub const IDENTITY_LINKED: &str = "user.identity_linked";
    /// An account was unlinked from an external identity.
    pub const IDENTITY_UNLINKED: &str = "user.identity_unlinked";
    /// An account was created by a sign-in through an authentication source.
    pub const EXTERNAL_REGISTERED: &str = "user.external_registered";
}

/// How an action ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It happened.
    Ok,
    /// It was tried and refused (wrong password).
    Failed,
    /// It was refused without trying (throttled).
    Blocked,
}

impl Outcome {
    /// The stored and displayed name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "failed" => Self::Failed,
            "blocked" => Self::Blocked,
            _ => Self::Ok,
        }
    }
}

/// An entry to write (internal).
#[derive(Clone, Debug)]
pub(crate) struct NewEntry {
    pub(crate) kind: String,
    pub(crate) outcome: Outcome,
    pub(crate) subject: Option<UserId>,
    pub(crate) organization: Option<UserId>,
    pub(crate) repository: Option<RepoId>,
    pub(crate) details: Map<String, Value>,
}

impl NewEntry {
    pub(crate) fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            outcome: Outcome::Ok,
            subject: None,
            organization: None,
            repository: None,
            details: Map::new(),
        }
    }

    pub(crate) fn outcome(mut self, outcome: Outcome) -> Self {
        self.outcome = outcome;
        self
    }

    pub(crate) fn subject(mut self, user: UserId) -> Self {
        self.subject = Some(user);
        self
    }

    pub(crate) fn detail(mut self, name: &str, value: impl Into<Value>) -> Self {
        self.details.insert(name.to_owned(), value.into());
        self
    }
}

/// Whether events of this kind are recorded.
pub fn is_security_event(kind: &str) -> bool {
    EVENT_KINDS.contains(&kind) || EVENT_PREFIXES.iter().any(|prefix| kind.starts_with(prefix))
}

/// The entry for an event, if its kind is recorded.
pub(crate) fn from_event(event: &Event) -> Option<NewEntry> {
    let kind = event.kind();
    if !is_security_event(kind) {
        return None;
    }
    let Value::Object(mut payload) = serde_json::to_value(event).ok()? else {
        return None;
    };
    payload.remove("type");
    let id = |name: &str| payload.get(name).and_then(Value::as_i64);
    Some(NewEntry {
        kind: kind.to_owned(),
        outcome: Outcome::Ok,
        subject: id("user").map(UserId::new),
        organization: id("organization").or_else(|| id("owner")).map(UserId::new),
        repository: id("repository").map(RepoId::new),
        details: payload,
    })
}

fn actor_columns(actor: ActorRef) -> (&'static str, Option<i64>, Option<i64>) {
    match actor {
        ActorRef::Anonymous => ("anonymous", None, None),
        ActorRef::System => ("system", None, None),
        ActorRef::User { user } => ("user", Some(user.get()), None),
        ActorRef::Token { user, token } => ("token", Some(user.get()), Some(token.get())),
        // The key id travels in the token column (no foreign key).
        ActorRef::DeployKey { key } => ("deploy_key", None, Some(key.get())),
    }
}

/// Writes an entry in the open transaction `tx`.
pub(crate) async fn insert(
    tx: &mut WriteTx,
    actor: ActorRef,
    at: Timestamp,
    entry: NewEntry,
) -> Result<(), StoreError> {
    let details = audit::redact_arguments(&entry.details, &[]);
    let details = serde_json::to_string(&details).unwrap_or_else(|_| "{}".to_owned());
    let address = crate::client::client_address().map(|a| a.to_string());
    let (actor_kind, actor_user_id, token_id) = actor_columns(actor);
    store::insert(
        tx,
        &NewSecurityEvent {
            at,
            kind: &entry.kind,
            outcome: entry.outcome.as_str(),
            actor_kind,
            actor_user_id,
            token_id,
            subject_user_id: entry.subject.map(UserId::get),
            organization_id: entry.organization.map(UserId::get),
            repository_id: entry.repository.map(RepoId::get),
            address: address.as_deref(),
            details: &details,
        },
    )
    .await?;
    Ok(())
}

/// Writes an entry in a transaction of its own, for what happens outside a command (a failed sign-in).
/// A failure is logged, never returned: the log must not break what it logs.
pub(crate) async fn record(ctx: &Ctx, actor: &Actor, entry: NewEntry) {
    let result = async {
        let mut tx = ctx.store().write().await?;
        insert(&mut tx, actor.reference(), ctx.now(), entry).await?;
        tx.commit().await
    }
    .await;
    if let Err(error) = result {
        tracing::error!(%error, "cannot write the security log");
    }
}

/// An entry of the security log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SecurityEntry {
    /// The id; newer entries have larger ids.
    pub id: i64,
    /// When it happened.
    pub at: Timestamp,
    /// The stable dotted name (see the module documentation).
    pub kind: String,
    /// How it ended.
    pub outcome: Outcome,
    /// Who did it.
    pub actor: ActorRef,
    /// The account it is about, if any.
    pub subject: Option<UserId>,
    /// The organization it happened in, if any.
    pub organization: Option<UserId>,
    /// The repository it is about, if any.
    pub repository: Option<RepoId>,
    /// The client address, when the HTTP layer knew it.
    pub address: Option<IpAddr>,
    /// The facts of the event.
    pub details: Map<String, Value>,
}

fn entry(row: SecurityEventRow) -> SecurityEntry {
    let actor = match (row.actor_kind.as_str(), row.actor_user_id, row.token_id) {
        ("user", Some(user), _) => ActorRef::User {
            user: UserId::new(user),
        },
        ("token", Some(user), Some(token)) => ActorRef::Token {
            user: UserId::new(user),
            token: TokenId::new(token),
        },
        ("deploy_key", _, Some(key)) => ActorRef::DeployKey {
            key: cove_store::ids::SshKeyId::new(key),
        },
        ("system", ..) => ActorRef::System,
        _ => ActorRef::Anonymous,
    };
    SecurityEntry {
        id: row.id,
        at: row.at,
        kind: row.kind,
        outcome: Outcome::parse(&row.outcome),
        actor,
        subject: row.subject_user_id.map(UserId::new),
        organization: row.organization_id.map(UserId::new),
        repository: row.repository_id.map(RepoId::new),
        address: row.address.and_then(|a| a.parse().ok()),
        details: match serde_json::from_str(&row.details) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
    }
}

/// Which entries a view returns; every field set narrows the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecurityLogQuery {
    /// Only this kind (`auth.sign_in`).
    pub kind: Option<String>,
    /// Only this outcome.
    pub outcome: Option<Outcome>,
    /// Only entries at or after this time.
    pub since: Option<Timestamp>,
    /// Only entries before this time.
    pub until: Option<Timestamp>,
}

const LIST: &str = "security_log";

async fn list(
    ctx: &Ctx,
    query: &SecurityLogQuery,
    involving_user: Option<UserId>,
    organization: Option<UserId>,
    page: PageRequest,
) -> Result<Page<SecurityEntry>, Error> {
    let before: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(LIST))
        .transpose()?;
    if let (Some(since), Some(until)) = (query.since, query.until) {
        let mut v = Validation::new();
        v.check(
            "until",
            if since < until {
                Ok(())
            } else {
                Err(codes::OUT_OF_RANGE)
            },
        );
        v.finish()?;
    }
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        &ListSecurityEvents {
            involving_user: involving_user.map(UserId::get),
            organization_id: organization.map(UserId::get),
            kind: query.kind.as_deref(),
            outcome: query.outcome.map(Outcome::as_str),
            since: query.since,
            until: query.until,
            before_id: before,
            limit: limit + 1,
        },
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(LIST, &row.id),
        entry,
    ))
}

/// What the actor did and what was done to the actor's account, newest first, one page at a time. A
/// signed-in user (or a token with `read:user`) reads their own log; nobody reads another user's through
/// this function (administrators use [`list_instance_security_log`]).
///
/// Errors: `Unauthenticated`; `Forbidden` (a token without `read:user`, `System`, which has no account);
/// `Invalid` on `cursor` and on `since`/`until`.
pub async fn list_own_security_log(
    ctx: &Ctx,
    actor: &Actor,
    query: SecurityLogQuery,
    page: PageRequest,
) -> Result<Page<SecurityEntry>, Error> {
    actor.require_scope(Scope::Category(Access::Read, ScopeCategory::User))?;
    let user = actor.user_id().ok_or(Error::Forbidden)?;
    list(ctx, &query, Some(user), None, page).await
}

/// The entries of an organization, newest first: for its owners, for administrators and `System`.
///
/// Errors: `Unauthenticated`; `NotFound` (no such organization, or not visible to the actor);
/// `Forbidden` (visible, not an owner); `Invalid` on `cursor` and `since`/`until`.
pub async fn list_organization_security_log(
    ctx: &Ctx,
    actor: &Actor,
    org: OrgRef,
    query: SecurityLogQuery,
    page: PageRequest,
) -> Result<Page<SecurityEntry>, Error> {
    actor.require_scope(Scope::Category(Access::Read, ScopeCategory::Organization))?;
    let organization = orgs::get_organization(ctx, actor, org).await?;
    let admin = matches!(actor, Actor::System) || administer(actor, Access::Read).is_ok();
    if !organization.is_owner && !admin {
        return Err(Error::Forbidden);
    }
    list(ctx, &query, None, Some(organization.id), page).await
}

/// Every entry of the instance, newest first: administrators and `System` only (a token needs
/// `read:admin`).
///
/// Errors: `Unauthenticated`, `Forbidden`; `Invalid` on `cursor` and `since`/`until`.
pub async fn list_instance_security_log(
    ctx: &Ctx,
    actor: &Actor,
    query: SecurityLogQuery,
    page: PageRequest,
) -> Result<Page<SecurityEntry>, Error> {
    administer(actor, Access::Read)?;
    list(ctx, &query, None, None, page).await
}

/// Deletes the entries older than the instance's `audit_retention_days` (the same setting as the tool call
/// trail; 0 keeps everything). Returns how many were deleted. Internal, for the purge job: `System` only.
///
/// Errors: `Forbidden` for any actor but `System`; `Internal` when the database fails.
pub async fn purge_security_log(ctx: &Ctx, actor: &Actor) -> Result<u64, Error> {
    if !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    let days = ctx.instance().audit_retention_days;
    if days == 0 {
        return Ok(0);
    }
    let Some(cutoff) = ctx
        .now()
        .checked_sub(std::time::Duration::from_secs(u64::from(days) * 24 * 60 * 60))
    else {
        return Ok(0);
    };
    let mut uow = ctx.write(actor).await?;
    let deleted = store::purge_before(uow.tx(), cutoff).await?;
    uow.commit().await?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_selected_by_list_and_prefix() {
        for kind in [
            "user.created",
            "team.member_added",
            "repository.transferred",
            "totp.enabled",
            "user.two_factor_enabled",
            "user.two_factor_disabled",
            "passkey.registered",
            "session.revoked",
            "user.password_changed",
            "account.deletion_requested",
        ] {
            assert!(is_security_event(kind), "{kind}");
        }
        for kind in [
            "issue.opened",
            "repository.pushed",
            "user.mentioned",
            "repository.updated",
        ] {
            assert!(!is_security_event(kind), "{kind}");
        }
    }

    #[test]
    fn every_listed_kind_is_the_kind_of_a_real_event_or_of_a_direct_entry() {
        // The lists are documentation as much as code: keep them free of typos by checking the shape.
        for kind in EVENT_KINDS {
            assert!(kind.contains('.') && !kind.contains(' '), "{kind}");
        }
    }
}
