//! Webhooks (E12.1, E12.2): hooks on repositories, organizations and the instance, delivered as jobs.
//! Developer documentation: `docs/dev/hooks.md`.
//!
//! | Function | Who may |
//! |---|---|
//! | [`create_hook`], [`update_hook`], [`delete_hook`], [`get_hook`], [`list_hooks`], [`list_deliveries`], [`get_delivery`], [`redeliver`], [`test_hook`] | **repository** hooks: admins of the repository (they are part of its settings); a token needs `write:repository` (`read:repository` to read). **Organization** hooks: owners of the organization (and administrators); a token needs `write:organization` (`read:organization`). **Instance** hooks: administrators; a token needs `write:admin` (`read:admin`) |
//!
//! A hook has a URL, a content type (`json`, or `form` with the payload in the field `payload`), an optional
//! **secret** (the body is signed with it, see [`signature`]), an optional **Authorization header** value,
//! the events it is sent ([`events`]), an optional branch filter and an active flag. The secret and the
//! header value are stored sealed with the instance key and are never shown again (`has_secret`,
//! `has_authorization_header`). A repository's hooks are the repository's own, those of its owner (when the
//! owner is an organization, set on the organization) and the instance's.
//!
//! # Delivery
//!
//! A command that causes an event writes a feed entry and, when a hook could apply, queues the job
//! `hooks.dispatch` in the same transaction (`outbox`); the job cuts the payloads (Gitea's formats,
//! `payload.rs`) for every matching hook and stores one **delivery** each plus a job `hooks.deliver`, which
//! sends it with the signature and headers, records request and response, and retries with the job
//! backoff. Deliveries are kept for the last [`DELIVERIES_KEPT`] per hook; they can be repeated
//! ([`redeliver`]) and a hook can be tried ([`test_hook`]).

pub(crate) mod dispatch;
pub mod events;
pub mod formats;
pub(crate) mod payload;
pub mod sender;
pub mod signature;

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::ids::{DeliveryId, RepoId, UserId, WebhookId};
use cove_store::webhooks::{self as store, DeliveryRow, HookRow, HookScope, NewHook};
use serde::Serialize;

use crate::actor::{Access, Actor};
use crate::auth_sources::secrets;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::instance::administer;
pub use crate::last_commits::JobFailure;
use crate::orgs::{OrgRef, OrgVisibility, policy as org_policy};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::users::rules as user_rules;
pub use cove_store::webhooks::DELIVERIES_KEPT;
pub(crate) use dispatch::outbox;
pub use dispatch::{DELIVER_JOB, DISPATCH_JOB, run_deliver_job, run_dispatch_job};
pub use events::{EventSelection, HookEvent, branch_matches};
pub use formats::HookFormat;
pub use sender::{BoxFuture, WebhookError, WebhookRequest, WebhookResponse, WebhookSender};

/// The most hooks one repository, organization or the instance can have.
pub const HOOKS_PER_SCOPE_MAX: i64 = 100;
/// The longest URL.
pub const URL_MAX_LEN: usize = 2048;
/// The longest name.
pub const NAME_MAX_LEN: usize = 255;
/// The longest secret.
pub const SECRET_MAX_LEN: usize = 255;
/// The longest Authorization header value.
pub const AUTHORIZATION_MAX_LEN: usize = 1024;
/// The longest branch filter.
pub const BRANCH_FILTER_MAX_LEN: usize = 255;
/// The most response bytes a delivery keeps.
pub const RESPONSE_BODY_KEPT: usize = 4096;

const HOOKS_LIST: &str = "hooks";
const DELIVERIES_LIST: &str = "hook_deliveries";

/// What the services need to know of the delivery of webhooks (`webhooks.*` settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookPolicy {
    /// One request takes at most this long.
    pub timeout: Duration,
    /// Attempts per delivery (the first one included).
    pub max_attempts: u32,
}

impl Default for HookPolicy {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_attempts: 5,
        }
    }
}

/// Whose hook it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookTarget {
    /// A repository's.
    Repository(RepoRef),
    /// An organization's: sent for every repository the organization owns.
    Organization(OrgRef),
    /// The acting user's: sent for every repository the user owns (E09.16).
    User,
    /// The instance's: sent for every repository.
    System,
}

/// The kind of a hook's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HookScopeKind {
    /// A repository's hook.
    Repository,
    /// An organization's hook.
    Organization,
    /// An instance hook.
    System,
}

/// How the body is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentType {
    /// `application/json`.
    Json,
    /// `application/x-www-form-urlencoded` with the JSON in the field `payload`.
    Form,
}

impl ContentType {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Form => "form",
        }
    }

    /// The type of a name (`json`, `form`; also the media types).
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "json" | "application/json" => Some(Self::Json),
            "form" | "application/x-www-form-urlencoded" => Some(Self::Form),
            _ => None,
        }
    }
}

/// A hook as an actor sees it. The secret and the header value are never shown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Hook {
    /// The id.
    pub id: WebhookId,
    /// Whose it is.
    pub scope: HookScopeKind,
    /// The repository of a repository hook.
    pub repository: Option<RepoId>,
    /// The organization of an organization hook.
    pub organization: Option<UserId>,
    /// A name for people; may be empty (user content).
    pub name: String,
    /// The URL (user content).
    pub url: String,
    /// How the body is sent.
    pub content_type: ContentType,
    /// A secret is set.
    pub has_secret: bool,
    /// An Authorization header value is set.
    pub has_authorization_header: bool,
    /// The events: `["*"]` for every event, else the chosen ones (groups expanded).
    pub events: Vec<String>,
    /// The branch filter; empty: all branches.
    pub branch_filter: String,
    /// The body format (E12.8).
    pub format: HookFormat,
    /// Switched on.
    pub active: bool,
    /// Who made it; `None` after that account was deleted.
    pub created_by: Option<UserId>,
    /// When it was made.
    pub created_at: Timestamp,
    /// The last change.
    pub updated_at: Timestamp,
}

impl Hook {
    fn from_row(row: HookRow) -> Result<Self, Error> {
        let scope = match row.scope.as_str() {
            "repository" => HookScopeKind::Repository,
            "owner" => HookScopeKind::Organization,
            "system" => HookScopeKind::System,
            _ => return Err(Error::Internal),
        };
        let selection = EventSelection::from_db(row.send_everything, &row.events);
        Ok(Self {
            id: row.id,
            scope,
            repository: row.repository_id,
            organization: row.owner_id,
            name: row.name,
            url: row.url,
            content_type: ContentType::parse(&row.content_type).ok_or(Error::Internal)?,
            has_secret: !row.secret.is_empty(),
            has_authorization_header: !row.authorization_header.is_empty(),
            events: selection.names(),
            branch_filter: row.branch_filter,
            format: HookFormat::parse(&row.format).ok_or(Error::Internal)?,
            active: row.active,
            created_by: row.created_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// The state of a delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// Waiting for an attempt, or for the next one after a failure.
    Pending,
    /// The receiver answered with a status 2xx.
    Succeeded,
    /// No attempt is left or a retry cannot help.
    Failed,
}

impl DeliveryState {
    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }

    fn parse(text: &str) -> Result<Self, Error> {
        match text {
            "pending" => Ok(Self::Pending),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            _ => Err(Error::Internal),
        }
    }
}

/// A delivery with the request and the answer of its last attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Delivery {
    /// The id.
    pub id: DeliveryId,
    /// The hook.
    pub hook: WebhookId,
    /// The id the receiver got in `X-Gitea-Delivery`.
    pub uuid: String,
    /// The hook event (`push`, `issue_assign`, ...).
    pub event: String,
    /// The state.
    pub state: DeliveryState,
    /// A test delivery.
    pub is_test: bool,
    /// The delivery this one repeats.
    pub redelivery_of: Option<DeliveryId>,
    /// The attempts made.
    pub attempts: u32,
    /// When it was made.
    pub created_at: Timestamp,
    /// When the last attempt ended.
    pub delivered_at: Option<Timestamp>,
    /// How long the last attempt took, in milliseconds.
    pub duration_ms: Option<u64>,
    /// The URL of the last attempt.
    pub request_url: String,
    /// The headers of the last attempt (the Authorization value is masked); `None` before the first.
    pub request_headers: Option<serde_json::Value>,
    /// The JSON payload (the body of the request; for the content type `form` it is the field `payload`).
    pub payload: String,
    /// The status of the answer; `None` when none came.
    pub response_status: Option<u16>,
    /// The headers of the answer.
    pub response_headers: Option<serde_json::Value>,
    /// The first bytes of the answer's body (user content of the receiver).
    pub response_body: String,
    /// Why the last attempt failed; empty after a success.
    pub error: String,
}

impl Delivery {
    fn from_row(row: DeliveryRow) -> Result<Self, Error> {
        let object = |text: &str| -> Option<serde_json::Value> {
            if text.is_empty() {
                None
            } else {
                serde_json::from_str(text).ok()
            }
        };
        Ok(Self {
            id: row.id,
            hook: row.webhook_id,
            uuid: row.uuid,
            event: row.event,
            state: DeliveryState::parse(&row.state)?,
            is_test: row.is_test,
            redelivery_of: row.redelivery_of,
            attempts: u32::try_from(row.attempts).unwrap_or(u32::MAX),
            created_at: row.created_at,
            delivered_at: row.delivered_at,
            duration_ms: row.duration_ms.and_then(|ms| u64::try_from(ms).ok()),
            request_url: row.request_url,
            request_headers: object(&row.request_headers),
            payload: row.payload,
            response_status: row.response_status.and_then(|s| u16::try_from(s).ok()),
            response_headers: object(&row.response_headers),
            response_body: row.response_body,
            error: row.error,
        })
    }
}

/// Input of [`create_hook`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateHook {
    /// Whose hook.
    pub target: HookTarget,
    /// A name for people.
    pub name: Option<String>,
    /// The URL: `http` or `https`, no credentials in it.
    pub url: String,
    /// How the body is sent; JSON when absent.
    pub content_type: Option<ContentType>,
    /// The secret to sign with; none when absent.
    pub secret: Option<String>,
    /// The value of an `Authorization` header to send; none when absent.
    pub authorization_header: Option<String>,
    /// The events (names, group names, or `*`); none selects nothing.
    pub events: Vec<String>,
    /// The branch filter (a glob such as `release/*`); all branches when absent.
    pub branch_filter: Option<String>,
    /// Switched on; default yes.
    pub active: Option<bool>,
    /// The body format; Gitea's JSON when absent.
    pub format: Option<HookFormat>,
}

/// Input of [`update_hook`]: what is absent stays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateHook {
    /// Whose hook.
    pub target: HookTarget,
    /// The hook.
    pub hook: WebhookId,
    /// A new name.
    pub name: Option<String>,
    /// A new URL.
    pub url: Option<String>,
    /// A new content type.
    pub content_type: Option<ContentType>,
    /// A new secret; an empty text removes it.
    pub secret: Option<String>,
    /// A new header value; an empty text removes it.
    pub authorization_header: Option<String>,
    /// New events (replaces the list).
    pub events: Option<Vec<String>>,
    /// A new branch filter; an empty text removes it.
    pub branch_filter: Option<String>,
    /// Switch on or off.
    pub active: Option<bool>,
    /// A new body format.
    pub format: Option<HookFormat>,
}

fn no_control(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

fn check_name(text: &str) -> Result<(), &'static str> {
    if text.chars().count() > NAME_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if !no_control(text) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn check_secret(text: &str) -> Result<(), &'static str> {
    if text.chars().count() > SECRET_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if !no_control(text) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn check_authorization(text: &str) -> Result<(), &'static str> {
    if text.len() > AUTHORIZATION_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if !no_control(text) || !text.is_ascii() {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn check_branch_filter(text: &str) -> Result<(), &'static str> {
    if text.chars().count() > BRANCH_FILTER_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if !no_control(text) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// Checks a URL: absolute, `http` or `https`, a host, no credentials, not longer than [`URL_MAX_LEN`]; and
/// what the sender refuses (an address of the internal network, see the settings).
fn check_url(ctx: &Ctx, text: &str) -> Result<(), &'static str> {
    if text.is_empty() {
        return Err(codes::REQUIRED);
    }
    if text.len() > URL_MAX_LEN {
        return Err(codes::TOO_LONG);
    }
    let url = url::Url::parse(text).map_err(|_| codes::INVALID)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(codes::INVALID);
    }
    if let Some(sender) = ctx.webhook_sender()
        && let Err(reason) = sender.check_url(&url)
    {
        tracing::debug!(%reason, "a webhook URL is refused");
        return Err(codes::NOT_ALLOWED);
    }
    Ok(())
}

fn parse_events(names: &[String]) -> Result<EventSelection, &'static str> {
    if names.len() > 100 {
        return Err(codes::TOO_LONG);
    }
    EventSelection::parse(names).map_err(|_| codes::UNKNOWN)
}

/// Where a hook lives, after the permission check.
struct Located {
    scope: HookScope,
    repository: Option<RepoId>,
    owner: Option<UserId>,
}

async fn locate(ctx: &Ctx, actor: &Actor, target: &HookTarget, write: bool) -> Result<Located, Error> {
    match target {
        HookTarget::Repository(repo) => {
            let wanted = if write {
                Wanted::SETTINGS
            } else {
                Wanted::read(Unit::Settings)
            };
            let mut resolver = access::Resolver::new(ctx, actor);
            let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
            let granted = resolver.authorize(Db::Reader(ctx.store()), row, wanted).await?;
            let id = granted.row().id;
            Ok(Located {
                scope: HookScope::Repository(id),
                repository: Some(id),
                owner: None,
            })
        }
        HookTarget::Organization(org) => {
            if write {
                org_policy::write(actor)?;
            } else {
                org_policy::read(actor, ctx.instance().require_sign_in)?;
            }
            let viewer = org_policy::viewer(actor);
            let row = match org {
                OrgRef::Id(id) => cove_store::orgs::get(ctx.store().reader(), *id, viewer).await?,
                OrgRef::Name(name) => {
                    cove_store::orgs::get_by_lower_name(
                        ctx.store().reader(),
                        &user_rules::lower_name(name),
                        viewer,
                    )
                    .await?
                }
            };
            let row = row.ok_or(Error::NotFound)?;
            let visibility = OrgVisibility::from_db(&row.visibility)?;
            if !org_policy::sees(actor, visibility, row.viewer_member || row.viewer_owner) {
                return Err(Error::NotFound);
            }
            org_policy::manage(actor, row.viewer_owner)?;
            Ok(Located {
                scope: HookScope::Owner(row.id),
                repository: None,
                owner: Some(row.id),
            })
        }
        HookTarget::User => {
            // Only the signed-in user's own hooks; a token needs `write:user` to change them and
            // `read:user` to read them.
            let id = if write {
                access::star(actor)?
            } else {
                match actor {
                    crate::actor::Actor::Token(token) => {
                        actor.require_scope(crate::actor::Scope::Category(
                            Access::Read,
                            crate::actor::ScopeCategory::User,
                        ))?;
                        token.user()
                    }
                    other => access::star(other)?,
                }
            };
            Ok(Located {
                scope: HookScope::Owner(id),
                repository: None,
                owner: Some(id),
            })
        }
        HookTarget::System => {
            administer(actor, if write { Access::Write } else { Access::Read })?;
            Ok(Located {
                scope: HookScope::System,
                repository: None,
                owner: None,
            })
        }
    }
}

fn scope_name(scope: HookScope) -> &'static str {
    match scope {
        HookScope::Repository(_) => "repository",
        HookScope::Owner(_) => "owner",
        HookScope::System => "system",
    }
}

fn same_scope(row: &HookRow, scope: HookScope) -> bool {
    match scope {
        HookScope::Repository(id) => row.repository_id == Some(id),
        HookScope::Owner(id) => row.owner_id == Some(id),
        HookScope::System => row.scope == "system",
    }
}

/// Makes a hook.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the repository or organization); `Invalid` on `url`
/// (`required`, `too_long`, `invalid`, `not_allowed`: the address is refused by the settings), `name`,
/// `secret`, `authorization_header`, `branch_filter` (`too_long`, `invalid`) and `events` (`unknown`,
/// `too_long`); `Conflict` with [`codes::LIMIT_REACHED`] ([`HOOKS_PER_SCOPE_MAX`] hooks).
pub async fn create_hook(ctx: &Ctx, actor: &Actor, input: CreateHook) -> Result<Hook, Error> {
    let located = locate(ctx, actor, &input.target, true).await?;
    let name = input.name.as_deref().map(str::trim).unwrap_or("");
    let secret = input.secret.as_deref().unwrap_or("");
    let authorization = input.authorization_header.as_deref().map(str::trim).unwrap_or("");
    let branch_filter = input.branch_filter.as_deref().map(str::trim).unwrap_or("");
    let url = input.url.trim();
    let mut v = Validation::new();
    v.check("url", check_url(ctx, url));
    v.check("name", check_name(name));
    v.check("secret", check_secret(secret));
    v.check("authorization_header", check_authorization(authorization));
    v.check("branch_filter", check_branch_filter(branch_filter));
    let selection = match parse_events(&input.events) {
        Ok(selection) => Some(selection),
        Err(code) => {
            v.check("events", Err(code));
            None
        }
    };
    v.finish()?;
    let selection = selection.ok_or(Error::Internal)?;
    let key = secrets::instance_key(ctx).await?;
    let sealed_secret = seal_optional(&key, secret)?;
    let sealed_header = seal_optional(&key, authorization)?;

    let mut uow = ctx.write(actor).await?;
    if store::count(uow.tx(), located.scope).await? >= HOOKS_PER_SCOPE_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &NewHook {
            scope: scope_name(located.scope),
            repository: located.repository,
            owner: located.owner,
            name,
            url,
            content_type: input.content_type.unwrap_or(ContentType::Json).as_str(),
            secret: &sealed_secret,
            authorization_header: &sealed_header,
            send_everything: selection.everything,
            events: &selection.to_db(),
            branch_filter,
            active: input.active.unwrap_or(true),
            created_by: actor.user_id(),
            now,
            format: input.format.unwrap_or(HookFormat::Gitea).as_str(),
        },
    )
    .await?;
    let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Hook::from_row(row)
}

fn seal_optional(key: &[u8; 32], plain: &str) -> Result<String, Error> {
    if plain.is_empty() {
        Ok(String::new())
    } else {
        secrets::seal(key, plain)
    }
}

async fn load_row(ctx: &Ctx, located: &Located, hook: WebhookId) -> Result<HookRow, Error> {
    store::get(ctx.store().reader(), hook)
        .await?
        .filter(|row| same_scope(row, located.scope))
        .ok_or(Error::NotFound)
}

/// One hook.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the owner, or no such hook of it).
pub async fn get_hook(ctx: &Ctx, actor: &Actor, target: HookTarget, hook: WebhookId) -> Result<Hook, Error> {
    let located = locate(ctx, actor, &target, false).await?;
    Hook::from_row(load_row(ctx, &located, hook).await?)
}

/// The hooks of an owner, oldest first.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_hooks(
    ctx: &Ctx,
    actor: &Actor,
    target: HookTarget,
    page: PageRequest,
) -> Result<Page<Hook>, Error> {
    let located = locate(ctx, actor, &target, false).await?;
    let after: Option<i64> = page.cursor.as_ref().map(|c| c.decode(HOOKS_LIST)).transpose()?;
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        located.scope,
        after.map(WebhookId::new),
        limit + 1,
    )
    .await?;
    let items = rows
        .into_iter()
        .map(Hook::from_row)
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |last| Cursor::encode(HOOKS_LIST, &last.id.get()),
        |item| item,
    ))
}

/// Changes a hook.
///
/// Errors: as [`create_hook`], and `NotFound` (no such hook of the owner).
pub async fn update_hook(ctx: &Ctx, actor: &Actor, input: UpdateHook) -> Result<Hook, Error> {
    let located = locate(ctx, actor, &input.target, true).await?;
    let mut v = Validation::new();
    if let Some(url) = input.url.as_deref() {
        v.check("url", check_url(ctx, url.trim()));
    }
    if let Some(name) = input.name.as_deref() {
        v.check("name", check_name(name.trim()));
    }
    if let Some(secret) = input.secret.as_deref() {
        v.check("secret", check_secret(secret));
    }
    if let Some(header) = input.authorization_header.as_deref() {
        v.check("authorization_header", check_authorization(header.trim()));
    }
    if let Some(filter) = input.branch_filter.as_deref() {
        v.check("branch_filter", check_branch_filter(filter.trim()));
    }
    let selection = match input.events.as_deref().map(parse_events) {
        None => None,
        Some(Ok(selection)) => Some(selection),
        Some(Err(code)) => {
            v.check("events", Err(code));
            None
        }
    };
    v.finish()?;
    let key = secrets::instance_key(ctx).await?;

    let mut uow = ctx.write(actor).await?;
    let mut row = store::get(uow.tx(), input.hook)
        .await?
        .filter(|row| same_scope(row, located.scope))
        .ok_or(Error::NotFound)?;
    if let Some(name) = &input.name {
        row.name = name.trim().to_owned();
    }
    if let Some(url) = &input.url {
        row.url = url.trim().to_owned();
    }
    if let Some(content_type) = input.content_type {
        row.content_type = content_type.as_str().to_owned();
    }
    if let Some(secret) = &input.secret {
        row.secret = seal_optional(&key, secret)?;
    }
    if let Some(header) = &input.authorization_header {
        row.authorization_header = seal_optional(&key, header.trim())?;
    }
    if let Some(selection) = selection {
        row.send_everything = selection.everything;
        row.events = selection.to_db();
    }
    if let Some(filter) = &input.branch_filter {
        row.branch_filter = filter.trim().to_owned();
    }
    if let Some(active) = input.active {
        row.active = active;
    }
    if let Some(format) = input.format {
        row.format = format.as_str().to_owned();
    }
    let now = uow.now();
    store::update(uow.tx(), &row, now).await?;
    let row = store::get(uow.tx(), input.hook).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Hook::from_row(row)
}

/// Deletes a hook with its deliveries.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn delete_hook(ctx: &Ctx, actor: &Actor, target: HookTarget, hook: WebhookId) -> Result<(), Error> {
    let located = locate(ctx, actor, &target, true).await?;
    let mut uow = ctx.write(actor).await?;
    store::get(uow.tx(), hook)
        .await?
        .filter(|row| same_scope(row, located.scope))
        .ok_or(Error::NotFound)?;
    store::delete(uow.tx(), hook).await?;
    uow.commit().await?;
    Ok(())
}

/// The deliveries of a hook, newest first.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_deliveries(
    ctx: &Ctx,
    actor: &Actor,
    target: HookTarget,
    hook: WebhookId,
    page: PageRequest,
) -> Result<Page<Delivery>, Error> {
    let located = locate(ctx, actor, &target, false).await?;
    load_row(ctx, &located, hook).await?;
    let before: Option<i64> = page
        .cursor
        .as_ref()
        .map(|c| c.decode(DELIVERIES_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows =
        store::list_deliveries(ctx.store().reader(), hook, before.map(DeliveryId::new), limit + 1).await?;
    let items = rows
        .into_iter()
        .map(Delivery::from_row)
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |last| Cursor::encode(DELIVERIES_LIST, &last.id.get()),
        |item| item,
    ))
}

/// One delivery with its request and response.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (also for a delivery of another hook).
pub async fn get_delivery(
    ctx: &Ctx,
    actor: &Actor,
    target: HookTarget,
    hook: WebhookId,
    delivery: DeliveryId,
) -> Result<Delivery, Error> {
    let located = locate(ctx, actor, &target, false).await?;
    load_row(ctx, &located, hook).await?;
    let row = store::get_delivery(ctx.store().reader(), delivery)
        .await?
        .filter(|row| row.webhook_id == hook)
        .ok_or(Error::NotFound)?;
    Delivery::from_row(row)
}

/// Sends a delivery again: a new delivery with the same event and payload is made and queued.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn redeliver(
    ctx: &Ctx,
    actor: &Actor,
    target: HookTarget,
    hook: WebhookId,
    delivery: DeliveryId,
) -> Result<Delivery, Error> {
    let located = locate(ctx, actor, &target, true).await?;
    load_row(ctx, &located, hook).await?;
    let old = store::get_delivery(ctx.store().reader(), delivery)
        .await?
        .filter(|row| row.webhook_id == hook)
        .ok_or(Error::NotFound)?;
    queue_delivery(
        ctx,
        actor,
        hook,
        &old.event,
        &old.payload,
        Some(old.id),
        old.is_test,
    )
    .await
}

/// Tries a hook: queues a delivery of a `push` event for the default branch of a repository (an
/// organization or instance hook: of the first repository there is is not looked for; a sample payload with
/// an empty repository is sent).
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn test_hook(
    ctx: &Ctx,
    actor: &Actor,
    target: HookTarget,
    hook: WebhookId,
) -> Result<Delivery, Error> {
    let located = locate(ctx, actor, &target, true).await?;
    load_row(ctx, &located, hook).await?;
    let payload = payload::test_payload(ctx, located.repository).await?;
    queue_delivery(ctx, actor, hook, HookEvent::Push.as_str(), &payload, None, true).await
}

async fn queue_delivery(
    ctx: &Ctx,
    actor: &Actor,
    hook: WebhookId,
    event: &str,
    payload: &str,
    redelivery_of: Option<DeliveryId>,
    is_test: bool,
) -> Result<Delivery, Error> {
    let uuid = dispatch::new_uuid()?;
    let mut uow = ctx.write(actor).await?;
    let now = uow.now();
    let id = store::insert_delivery(
        uow.tx(),
        &store::NewDelivery {
            webhook: hook,
            uuid: &uuid,
            event,
            payload,
            source: None,
            redelivery_of,
            is_test,
            now,
        },
    )
    .await?
    .ok_or(Error::Internal)?;
    dispatch::enqueue_delivery(&mut uow, ctx, id).await?;
    let row = store::get_delivery(uow.tx(), id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Delivery::from_row(row)
}
