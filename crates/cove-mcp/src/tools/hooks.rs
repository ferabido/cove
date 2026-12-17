//! The `hooks` toolset: webhooks (E12.4), commit statuses (E12.3) and the event feed (E03.13).
//!
//! The rules (who may manage a hook, which addresses are refused, how deliveries are signed and retried) are
//! in `cove_core::hooks`; the tools translate. A hook's secret and Authorization header can be set and
//! replaced but are never shown. Texts of other people (names, URLs, descriptions, response bodies) come
//! back as delimited data.

use cove_core::feed::{self, ReadFeed, ThreadKind};
use cove_core::hooks::{self, ContentType, CreateHook, HookTarget, UpdateHook};
use cove_core::orgs::OrgRef;
use cove_core::push_rules::{self, CreatePushRule, RuleAction};
use cove_core::repos::RepoRef;
use cove_core::statuses::{self, CommitState, CreateCommitStatus};
use cove_core::{Access, DeliveryId, Scope, ScopeCategory, WebhookId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::{RepositoryArg, check_confirm};

const READ_ADMIN: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Admin)];
const WRITE_ADMIN: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Admin)];
const READ_REPO: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_REPO: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];
// A hook of an organization or of the instance has other scopes than one of a repository; the tool takes
// any of them and the service checks the one that applies.
const READ_HOOKS: &[Scope] = &[
    Scope::Category(Access::Read, ScopeCategory::Repository),
    Scope::Category(Access::Read, ScopeCategory::Organization),
    Scope::Category(Access::Read, ScopeCategory::Admin),
];
const WRITE_HOOKS: &[Scope] = &[
    Scope::Category(Access::Write, ScopeCategory::Repository),
    Scope::Category(Access::Write, ScopeCategory::Organization),
    Scope::Category(Access::Write, ScopeCategory::Admin),
];

macro_rules! spec {
    ($ident:ident, $name:literal, $title:literal, $desc:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $ident: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $desc,
            toolset: "hooks",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    CREATE_HOOK,
    "create_hook",
    "Create a webhook",
    "Create a webhook that POSTs events to a URL in Gitea's payload format and headers, signed with an HMAC when a secret is set. Give exactly one of `repository` (needs admin access), `organization` (needs ownership) or `instance` true (needs an administrator). `events` lists names (`push`, `create`, `delete`, `issues`, `issue_comment`, `pull_request`, `repository`, `status`, ...; `issues` and `pull_request` include their sub-events) or `*`. Internal addresses are refused unless allowed by the administrator. The secret and Authorization value are never shown again.",
    Effect::Write { idempotent: false },
    WRITE_HOOKS
);
spec!(
    UPDATE_HOOK,
    "update_hook",
    "Update a webhook",
    "Change a webhook: URL, name, content type (`json` or `form`), events, branch filter (a glob such as `release/*`, matched against the branch or, for pull requests, the base branch), active flag, secret and Authorization value (an empty text removes it). What is not given stays. Same targets and permissions as create_hook.",
    Effect::Write { idempotent: true },
    WRITE_HOOKS
);
spec!(
    LIST_HOOKS,
    "list_hooks",
    "List webhooks",
    "List the webhooks of a repository, an organization or the instance (give exactly one of `repository`, `organization`, `instance`), oldest first, one page at a time. Secrets are never shown, only whether one is set.",
    Effect::Read,
    READ_HOOKS
);
spec!(
    GET_HOOK,
    "get_hook",
    "Get a webhook",
    "Get one webhook by id: URL, events, branch filter, whether it is active and whether it has a secret and an Authorization value.",
    Effect::Read,
    READ_HOOKS
);
spec!(
    DELETE_HOOK,
    "delete_hook",
    "Delete a webhook",
    "Delete a webhook with its delivery history; nothing is sent to it any more. Give confirm with the hook's URL. Same targets and permissions as create_hook.",
    Effect::Destructive { idempotent: false },
    WRITE_HOOKS
);
spec!(
    CREATE_PUSH_RULE,
    "create_push_rule",
    "Create a push rule",
    "Create a declarative push rule (administrators only; the server never runs hook scripts). It refuses changes to references matching `ref_glob` (full name, such as `refs/heads/release/*`; `*` and `?` wildcards) for the `actions` (`create`, `update`, `force_update`, `delete`; all when empty). With `require_push_option` a push passes when the client sent `git push -o <option>`. With `repository` it applies to that repository, else to all. Applies to administrators too; cannot inspect commit contents.",
    Effect::Write { idempotent: false },
    WRITE_ADMIN
);
spec!(
    LIST_PUSH_RULES,
    "list_push_rules",
    "List push rules",
    "List the push rules (administrators only), oldest first, one page at a time; with `repository` only those of that repository.",
    Effect::Read,
    READ_ADMIN
);
spec!(
    DELETE_PUSH_RULE,
    "delete_push_rule",
    "Delete a push rule",
    "Delete a push rule (administrators only); pushes it refused are accepted afterwards. Give confirm with the rule's glob.",
    Effect::Destructive { idempotent: false },
    WRITE_ADMIN
);
spec!(
    LIST_HOOK_DELIVERIES,
    "list_hook_deliveries",
    "List webhook deliveries",
    "List the deliveries of a webhook, newest first, one page at a time: event, state (pending, succeeded, failed), attempts, the status of the receiver's answer and the error. The last 200 are kept.",
    Effect::Read,
    READ_HOOKS
);
spec!(
    GET_HOOK_DELIVERY,
    "get_hook_delivery",
    "Get a webhook delivery",
    "Get one delivery with the request of its last attempt (URL, headers with the Authorization value masked), the JSON payload and the answer (status, headers, the first bytes of the body).",
    Effect::Read,
    READ_HOOKS
);
spec!(
    REDELIVER_HOOK_DELIVERY,
    "redeliver_hook_delivery",
    "Send a delivery again",
    "Send a delivery again: a new delivery with the same event and payload is queued for the hook (it is sent in the background; read it with get_hook_delivery).",
    Effect::Write { idempotent: false },
    WRITE_HOOKS
);
spec!(
    TEST_HOOK,
    "test_hook",
    "Try a webhook",
    "Queue a test delivery to a webhook: a `push` payload for the default branch without commits. It is sent in the background even when the hook is switched off; read the result with get_hook_delivery.",
    Effect::Write { idempotent: false },
    WRITE_HOOKS
);
spec!(
    CREATE_COMMIT_STATUS,
    "create_commit_status",
    "Report a commit status",
    "Report the status of a commit for a context (for example `ci/build`): state pending, running, success, failure, error, warning or skipped, with an optional link and description. Reporting the same context again updates it. `revision` is a commit, branch or tag; it is stored as the commit it names. Needs write access to the code of the repository.",
    Effect::Write { idempotent: true },
    WRITE_REPO
);
spec!(
    LIST_COMMIT_STATUSES,
    "list_commit_statuses",
    "List commit statuses",
    "List the statuses reported for a commit (a commit, branch or tag), by context, one page at a time.",
    Effect::Read,
    READ_REPO
);
spec!(
    GET_COMBINED_STATUS,
    "get_combined_status",
    "Get the combined commit status",
    "Get the combined status of a commit: `failure` when any context is failure, error or warning; `success` when there is at least one and all are success or skipped; otherwise `pending`. With the statuses it is made of.",
    Effect::Read,
    READ_REPO
);
spec!(
    GET_EVENT_FEED,
    "get_event_feed",
    "Follow the event feed",
    "Read what happened in the repositories you can read, oldest first: pushes, issues, comments, pull requests, reviews and commit statuses. Pass the previous `next_cursor` to get only what came after; each event is returned once. Without a cursor it starts at the oldest entry kept (30 days); `from_now` starts after the newest. Filter by repository, thread number and kinds such as `issue.opened`. `has_more` means more is waiting.",
    Effect::Read,
    READ_REPO
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(CREATE_HOOK, create_hook)
        .add(UPDATE_HOOK, update_hook)
        .add(LIST_HOOKS, list_hooks)
        .add(GET_HOOK, get_hook)
        .add(DELETE_HOOK, delete_hook)
        .add(CREATE_PUSH_RULE, create_push_rule)
        .add(LIST_PUSH_RULES, list_push_rules)
        .add(DELETE_PUSH_RULE, delete_push_rule)
        .add(LIST_HOOK_DELIVERIES, list_hook_deliveries)
        .add(GET_HOOK_DELIVERY, get_hook_delivery)
        .add(REDELIVER_HOOK_DELIVERY, redeliver_hook_delivery)
        .add(TEST_HOOK, test_hook)
        .add(CREATE_COMMIT_STATUS, create_commit_status)
        .add(LIST_COMMIT_STATUSES, list_commit_statuses)
        .add(GET_COMBINED_STATUS, get_combined_status)
        .add(GET_EVENT_FEED, get_event_feed);
}

/// Whose hooks: exactly one of the four fields.
#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct HookOwner {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name; hooks fire for every repository it owns.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for the hooks of the instance (administrators only).
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
}

impl HookOwner {
    fn target(self) -> Result<HookTarget, ToolError> {
        match (self.repository, self.organization, self.instance, self.user) {
            (Some(repo), None, false, false) => Ok(HookTarget::Repository(RepoRef::from(repo))),
            (None, Some(org), false, false) => Ok(HookTarget::Organization(OrgRef::Name(org))),
            (None, None, true, false) => Ok(HookTarget::System),
            (None, None, false, true) => Ok(HookTarget::User),
            _ => Err(ToolError::invalid("repository", cove_core::codes::INVALID)),
        }
    }
}

fn content_type(text: Option<&str>) -> Result<Option<ContentType>, ToolError> {
    match text {
        None => Ok(None),
        Some(text) => ContentType::parse(text)
            .map(Some)
            .ok_or_else(|| ToolError::invalid("content_type", cove_core::codes::UNKNOWN)),
    }
}

fn format(text: Option<&str>) -> Result<Option<hooks::HookFormat>, ToolError> {
    match text {
        None => Ok(None),
        Some(text) => hooks::HookFormat::parse(text)
            .map(Some)
            .ok_or_else(|| ToolError::invalid("format", cove_core::codes::UNKNOWN)),
    }
}

/// Input of `create_hook`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateHookInput {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for an instance hook.
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
    /// The URL to POST to (`http` or `https`, no credentials in it).
    pub url: String,
    /// A name for people, at most 255 characters.
    #[serde(default)]
    pub name: Option<String>,
    /// `json` (default) or `form` (the JSON in the field `payload`).
    #[serde(default)]
    pub content_type: Option<String>,
    /// The body format: `gitea` (default, Gitea's JSON), `slack`, `discord`, `msteams`, `telegram`, `matrix`,
    /// `feishu`, `dingtalk`, `wechatwork` or `packagist` (push events only). Chat formats are always JSON.
    #[serde(default)]
    pub format: Option<String>,
    /// The secret the body is signed with (HMAC-SHA256 in `X-Gitea-Signature` and `X-Hub-Signature-256`).
    #[serde(default)]
    pub secret: Option<String>,
    /// The value of an `Authorization` header to send, for example `Bearer abc`.
    #[serde(default)]
    pub authorization_header: Option<String>,
    /// Event names, groups or `*`.
    #[serde(default)]
    pub events: Vec<String>,
    /// Only for branches matching this glob.
    #[serde(default)]
    pub branch_filter: Option<String>,
    /// Switched on; default true.
    #[serde(default)]
    pub active: Option<bool>,
}

/// Input of `update_hook`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateHookInput {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for an instance hook.
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
    /// The hook's id.
    pub hook: i64,
    /// A new URL.
    #[serde(default)]
    pub url: Option<String>,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// `json` or `form`.
    #[serde(default)]
    pub content_type: Option<String>,
    /// The body format: `gitea` (default, Gitea's JSON), `slack`, `discord`, `msteams`, `telegram`, `matrix`,
    /// `feishu`, `dingtalk`, `wechatwork` or `packagist` (push events only). Chat formats are always JSON.
    #[serde(default)]
    pub format: Option<String>,
    /// A new secret; an empty text removes it.
    #[serde(default)]
    pub secret: Option<String>,
    /// A new Authorization value; an empty text removes it.
    #[serde(default)]
    pub authorization_header: Option<String>,
    /// New events; replaces the list.
    #[serde(default)]
    pub events: Option<Vec<String>>,
    /// A new branch filter; an empty text removes it.
    #[serde(default)]
    pub branch_filter: Option<String>,
    /// Switch on or off.
    #[serde(default)]
    pub active: Option<bool>,
}

/// Input of `list_hooks`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListHooksInput {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for the instance's hooks.
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most hooks on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_hook`, `test_hook`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookInput {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for an instance hook.
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
    /// The hook's id.
    pub hook: i64,
}

/// Input of `delete_hook`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteHookInput {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for an instance hook.
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
    /// The hook's id.
    pub hook: i64,
    /// The hook's URL, to confirm which hook is deleted. A wrong value changes nothing.
    pub confirm: String,
}

/// Input of `list_hook_deliveries`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListDeliveriesInput {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for an instance hook.
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
    /// The hook's id.
    pub hook: i64,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most deliveries on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_hook_delivery` and `redeliver_hook_delivery`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryInput {
    /// A repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// An organization's name.
    #[serde(default)]
    pub organization: Option<String>,
    /// True for an instance hook.
    #[serde(default)]
    pub instance: bool,
    /// True for the acting user's own hooks (every repository the user owns).
    #[serde(default)]
    pub user: bool,
    /// The hook's id.
    pub hook: i64,
    /// The delivery's id, from list_hook_deliveries.
    pub delivery: i64,
}

/// A webhook.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HookView {
    /// The stable id.
    pub id: i64,
    /// `repository`, `organization` or `system`.
    pub scope: String,
    /// The repository's id of a repository hook.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<i64>,
    /// The organization's id of an organization hook.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<i64>,
    /// The name (user content).
    pub name: Untrusted,
    /// The URL (user content).
    pub url: Untrusted,
    /// `json` or `form`.
    pub content_type: String,
    /// The body format (`gitea`, `slack`, ...).
    pub format: String,
    /// A secret is set.
    pub has_secret: bool,
    /// An Authorization value is set.
    pub has_authorization_header: bool,
    /// The events, `["*"]` for all.
    pub events: Vec<String>,
    /// The branch filter; empty for all branches.
    pub branch_filter: Untrusted,
    /// Switched on.
    pub active: bool,
    /// When it was made (RFC 3339, UTC).
    pub created_at: String,
    /// The last change (RFC 3339, UTC).
    pub updated_at: String,
}

impl From<hooks::Hook> for HookView {
    fn from(h: hooks::Hook) -> Self {
        HookView {
            id: h.id.get(),
            scope: serde_json::to_value(h.scope)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            repository_id: h.repository.map(|r| r.get()),
            organization_id: h.organization.map(|o| o.get()),
            name: Untrusted::new(h.name),
            url: Untrusted::new(h.url),
            content_type: h.content_type.as_str().to_owned(),
            format: h.format.as_str().to_owned(),
            has_secret: h.has_secret,
            has_authorization_header: h.has_authorization_header,
            events: h.events,
            branch_filter: Untrusted::new(h.branch_filter),
            active: h.active,
            created_at: h.created_at.to_string(),
            updated_at: h.updated_at.to_string(),
        }
    }
}

impl ToolOutput for HookView {}

/// A delivery.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeliveryView {
    /// The stable id.
    pub id: i64,
    /// The hook's id.
    pub hook_id: i64,
    /// The id the receiver got in `X-Gitea-Delivery`.
    pub uuid: String,
    /// The event name.
    pub event: String,
    /// `pending`, `succeeded` or `failed`.
    pub state: String,
    /// A test delivery.
    pub is_test: bool,
    /// The delivery this one repeats.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redelivery_of: Option<i64>,
    /// The attempts made.
    pub attempts: u32,
    /// When it was made (RFC 3339, UTC).
    pub created_at: String,
    /// When the last attempt ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<String>,
    /// How long the last attempt took.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// The URL of the last attempt (user content).
    pub request_url: Untrusted,
    /// The status of the receiver's answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_status: Option<u16>,
    /// Why the last attempt failed (user content: it can carry text of the receiving server); absent
    /// after a success.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Untrusted>,
}

impl From<hooks::Delivery> for DeliveryView {
    fn from(d: hooks::Delivery) -> Self {
        DeliveryView {
            id: d.id.get(),
            hook_id: d.hook.get(),
            uuid: d.uuid,
            event: d.event,
            state: d.state.as_str().to_owned(),
            is_test: d.is_test,
            redelivery_of: d.redelivery_of.map(|i| i.get()),
            attempts: d.attempts,
            created_at: d.created_at.to_string(),
            delivered_at: d.delivered_at.map(|t| t.to_string()),
            duration_ms: d.duration_ms,
            request_url: Untrusted::new(d.request_url),
            response_status: d.response_status,
            error: Untrusted::non_empty(&d.error),
        }
    }
}

impl ToolOutput for DeliveryView {}

/// A delivery with its request and response.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DeliveryDetail {
    /// The delivery.
    #[serde(flatten)]
    pub delivery: DeliveryView,
    /// The request headers of the last attempt; the Authorization value is masked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_headers: Option<serde_json::Value>,
    /// The JSON payload (user content).
    pub payload: Untrusted,
    /// The answer's headers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_headers: Option<serde_json::Value>,
    /// The first bytes of the answer's body (user content of the receiver).
    pub response_body: Untrusted,
}

impl ToolOutput for DeliveryDetail {}

/// The result of `delete_hook`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HookDeleted {
    /// The id of the deleted hook.
    pub id: i64,
    /// What happened.
    pub message: String,
}

impl ToolOutput for HookDeleted {}

async fn create_hook(call: ToolCall, input: CreateHookInput) -> Result<HookView, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    let hook = hooks::create_hook(
        call.ctx(),
        call.actor(),
        CreateHook {
            target,
            name: input.name,
            url: input.url,
            content_type: content_type(input.content_type.as_deref())?,
            secret: input.secret,
            authorization_header: input.authorization_header,
            events: input.events,
            branch_filter: input.branch_filter,
            active: input.active,
            format: format(input.format.as_deref())?,
        },
    )
    .await?;
    Ok(hook.into())
}

async fn update_hook(call: ToolCall, input: UpdateHookInput) -> Result<HookView, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    let hook = hooks::update_hook(
        call.ctx(),
        call.actor(),
        UpdateHook {
            target,
            hook: WebhookId::new(input.hook),
            name: input.name,
            url: input.url,
            content_type: content_type(input.content_type.as_deref())?,
            secret: input.secret,
            authorization_header: input.authorization_header,
            events: input.events,
            branch_filter: input.branch_filter,
            active: input.active,
            format: format(input.format.as_deref())?,
        },
    )
    .await?;
    Ok(hook.into())
}

async fn list_hooks(call: ToolCall, input: ListHooksInput) -> Result<Listing<HookView>, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    call.page(
        input.cursor,
        input.limit,
        |page| hooks::list_hooks(call.ctx(), call.actor(), target.clone(), page),
        HookView::from,
    )
    .await
}

async fn get_hook(call: ToolCall, input: HookInput) -> Result<HookView, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    Ok(
        hooks::get_hook(call.ctx(), call.actor(), target, WebhookId::new(input.hook))
            .await?
            .into(),
    )
}

async fn delete_hook(call: ToolCall, input: DeleteHookInput) -> Result<HookDeleted, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    let id = WebhookId::new(input.hook);
    // NotFound for a hook that is not the actor's, before the confirmation says anything.
    let hook = hooks::get_hook(call.ctx(), call.actor(), target.clone(), id).await?;
    check_confirm(&input.confirm, &hook.url)?;
    hooks::delete_hook(call.ctx(), call.actor(), target, id).await?;
    Ok(HookDeleted {
        id: id.get(),
        message: "The webhook and its deliveries are deleted; nothing is sent to it any more.".to_owned(),
    })
}

async fn list_hook_deliveries(
    call: ToolCall,
    input: ListDeliveriesInput,
) -> Result<Listing<DeliveryView>, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    let hook = WebhookId::new(input.hook);
    call.page(
        input.cursor,
        input.limit,
        |page| hooks::list_deliveries(call.ctx(), call.actor(), target.clone(), hook, page),
        DeliveryView::from,
    )
    .await
}

fn detail(d: hooks::Delivery) -> DeliveryDetail {
    DeliveryDetail {
        request_headers: d.request_headers.clone(),
        payload: Untrusted::new(d.payload.clone()),
        response_headers: d.response_headers.clone(),
        response_body: Untrusted::new(d.response_body.clone()),
        delivery: d.into(),
    }
}

async fn get_hook_delivery(call: ToolCall, input: DeliveryInput) -> Result<DeliveryDetail, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    let delivery = hooks::get_delivery(
        call.ctx(),
        call.actor(),
        target,
        WebhookId::new(input.hook),
        DeliveryId::new(input.delivery),
    )
    .await?;
    Ok(detail(delivery))
}

async fn redeliver_hook_delivery(call: ToolCall, input: DeliveryInput) -> Result<DeliveryView, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    Ok(hooks::redeliver(
        call.ctx(),
        call.actor(),
        target,
        WebhookId::new(input.hook),
        DeliveryId::new(input.delivery),
    )
    .await?
    .into())
}

async fn test_hook(call: ToolCall, input: HookInput) -> Result<DeliveryView, ToolError> {
    let target = HookOwner {
        repository: input.repository,
        organization: input.organization,
        instance: input.instance,
        user: input.user,
    }
    .target()?;
    Ok(
        hooks::test_hook(call.ctx(), call.actor(), target, WebhookId::new(input.hook))
            .await?
            .into(),
    )
}

/// Input of `create_commit_status`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateCommitStatusInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The commit, branch or tag.
    pub revision: String,
    /// `pending`, `running`, `success`, `failure`, `error`, `warning` or `skipped`.
    pub state: String,
    /// What reports, at most 255 characters; default `default`.
    #[serde(default)]
    pub context: Option<String>,
    /// A link to the details (`http` or `https`).
    #[serde(default)]
    pub target_url: Option<String>,
    /// A short description, at most 1024 characters.
    #[serde(default)]
    pub description: Option<String>,
}

/// Input of `list_commit_statuses`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitStatusesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The commit, branch or tag; the default branch's head when omitted.
    #[serde(default)]
    pub revision: Option<String>,
    /// The next_cursor of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most statuses on the page, 1 to 100.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `get_combined_status`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CombinedStatusInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The commit, branch or tag; the default branch's head when omitted.
    #[serde(default)]
    pub revision: Option<String>,
}

/// A commit status.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StatusView {
    /// The stable id.
    pub id: i64,
    /// The commit (hex).
    pub sha: String,
    /// What reported (user content).
    pub context: Untrusted,
    /// The state.
    pub state: String,
    /// The link (user content).
    pub target_url: Untrusted,
    /// The description (user content).
    pub description: Untrusted,
    /// The user who reported last; absent after that account was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    /// When it was first reported (RFC 3339, UTC).
    pub created_at: String,
    /// The last change (RFC 3339, UTC).
    pub updated_at: String,
}

impl From<statuses::CommitStatus> for StatusView {
    fn from(s: statuses::CommitStatus) -> Self {
        StatusView {
            id: s.id.get(),
            sha: s.sha,
            context: Untrusted::new(s.context),
            state: s.state.as_str().to_owned(),
            target_url: Untrusted::new(s.target_url),
            description: Untrusted::new(s.description),
            creator: s.creator.map(|c| c.name),
            created_at: s.created_at.to_string(),
            updated_at: s.updated_at.to_string(),
        }
    }
}

impl ToolOutput for StatusView {}

/// The combined status of a commit.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CombinedView {
    /// The commit (hex).
    pub sha: String,
    /// `pending`, `success` or `failure`.
    pub state: String,
    /// How many contexts reported.
    pub total_count: u64,
    /// The statuses, by context.
    pub statuses: Vec<StatusView>,
}

impl ToolOutput for CombinedView {}

async fn create_commit_status(
    call: ToolCall,
    input: CreateCommitStatusInput,
) -> Result<StatusView, ToolError> {
    let state = CommitState::parse(&input.state)
        .ok_or_else(|| ToolError::invalid("state", cove_core::codes::UNKNOWN))?;
    let status = statuses::create_commit_status(
        call.ctx(),
        call.actor(),
        CreateCommitStatus {
            repo: input.repository.into(),
            revision: input.revision,
            context: input.context,
            state,
            target_url: input.target_url,
            description: input.description,
        },
    )
    .await?;
    Ok(status.into())
}

async fn list_commit_statuses(
    call: ToolCall,
    input: CommitStatusesInput,
) -> Result<Listing<StatusView>, ToolError> {
    let repo = RepoRef::from(input.repository);
    let revision = input.revision.unwrap_or_else(|| "HEAD".to_owned());
    call.page(
        input.cursor,
        input.limit,
        |page| statuses::list_commit_statuses(call.ctx(), call.actor(), repo.clone(), &revision, page),
        StatusView::from,
    )
    .await
}

async fn get_combined_status(call: ToolCall, input: CombinedStatusInput) -> Result<CombinedView, ToolError> {
    let revision = input.revision.unwrap_or_else(|| "HEAD".to_owned());
    let combined =
        statuses::get_combined_status(call.ctx(), call.actor(), input.repository.into(), &revision).await?;
    Ok(CombinedView {
        sha: combined.sha,
        state: combined.state.as_str().to_owned(),
        total_count: combined.total_count,
        statuses: combined.statuses.into_iter().map(StatusView::from).collect(),
    })
}

/// Input of `get_event_feed`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventFeedInput {
    /// The next_cursor of the previous answer; omit to start.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Start after the newest entry (no items, a cursor to poll from); only without a cursor.
    #[serde(default)]
    pub from_now: bool,
    /// Only this repository: its numeric id, or `{"owner": ..., "name": ...}`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// Only this issue or pull request number of `repository`.
    #[serde(default)]
    pub thread: Option<i64>,
    /// `issue` or `pull_request` for `thread`.
    #[serde(default)]
    pub thread_kind: Option<String>,
    /// Only these kinds, for example `issue.opened`, `repository.pushed`, `issue.comment_created`,
    /// `commit_status.changed`; at most 20.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// The most entries, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// One entry of the feed.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FeedEntryView {
    /// The position in the feed.
    pub seq: i64,
    /// The kind of event.
    pub kind: String,
    /// When it happened (RFC 3339, UTC).
    pub at: String,
    /// The repository as `owner/name`.
    pub repository: String,
    /// The repository's id.
    pub repository_id: i64,
    /// `issue` or `pull_request`, when the event is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_kind: Option<String>,
    /// Its number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<i64>,
    /// Who caused it: `user`, `token`, `system`, `deploy_key` or `anonymous`.
    pub actor_kind: String,
    /// The user's name, when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// The event: its type and the ids it names (read the issue or comment for its text).
    pub event: serde_json::Value,
}

/// An answer of `get_event_feed`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct EventFeedView {
    /// The entries, oldest first.
    pub items: Vec<FeedEntryView>,
    /// Pass this as `cursor` to get what comes after; always present.
    pub next_cursor: String,
    /// More entries are waiting right now.
    pub has_more: bool,
}

impl ToolOutput for EventFeedView {}

async fn get_event_feed(call: ToolCall, input: EventFeedInput) -> Result<EventFeedView, ToolError> {
    let thread = match (input.thread, input.thread_kind.as_deref()) {
        (None, _) => None,
        (Some(number), kind) => {
            let kind = match kind {
                None | Some("issue") => ThreadKind::Issue,
                Some("pull_request") => ThreadKind::PullRequest,
                Some(_) => return Err(ToolError::invalid("thread_kind", cove_core::codes::UNKNOWN)),
            };
            Some((kind, number))
        }
    };
    let batch = feed::list_events(
        call.ctx(),
        call.actor(),
        ReadFeed {
            cursor: input.cursor.map(cove_core::Cursor::from),
            from_now: input.from_now,
            repository: input.repository.map(RepoRef::from),
            thread,
            kinds: input.kinds,
            limit: input.limit,
        },
    )
    .await?;
    Ok(EventFeedView {
        next_cursor: batch.cursor.as_str().to_owned(),
        has_more: batch.has_more,
        items: batch
            .items
            .into_iter()
            .map(|item| FeedEntryView {
                seq: item.seq,
                kind: item.kind,
                at: item.at.to_string(),
                repository: format!("{}/{}", item.repository.owner, item.repository.name),
                repository_id: item.repository.id.get(),
                thread_kind: item.thread.map(|t| t.kind.as_str().to_owned()),
                thread: item.thread.map(|t| t.number),
                actor_kind: item.actor.kind,
                actor: item.actor.user.map(|u| u.name).filter(|n| !n.is_empty()),
                event: item.event,
            })
            .collect(),
    })
}

/// Input of `create_push_rule`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePushRuleInput {
    /// The glob of the full reference names, for example `refs/heads/release/*`.
    pub ref_glob: String,
    /// A repository (id or `{"owner": ..., "name": ...}`); omit for a rule of every repository.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// The actions: `create`, `update`, `force_update`, `delete`; all when empty or omitted.
    #[serde(default)]
    pub actions: Vec<String>,
    /// A push option that lets a change pass (`git push -o <option>`); without it the change is refused.
    #[serde(default)]
    pub require_push_option: Option<String>,
    /// A name for people.
    #[serde(default)]
    pub name: Option<String>,
    /// The sentence the client sees when a push is refused.
    #[serde(default)]
    pub message: Option<String>,
}

/// Input of `list_push_rules`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPushRulesInput {
    /// Only the rules of this repository.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most rules on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `delete_push_rule`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeletePushRuleInput {
    /// The rule's id.
    pub rule: i64,
    /// The rule's glob, to confirm which rule is deleted. A wrong value changes nothing.
    pub confirm: String,
}

/// A push rule.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PushRuleView {
    /// The stable id.
    pub id: i64,
    /// The repository's id; absent for a rule of every repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<i64>,
    /// The name (user content).
    pub name: Untrusted,
    /// The reference glob (user content).
    pub ref_glob: Untrusted,
    /// The actions it covers.
    pub actions: Vec<String>,
    /// The push option that lets a change pass; empty: always refused.
    pub require_push_option: String,
    /// The sentence for the client (user content).
    pub message: Untrusted,
    /// Switched on.
    pub active: bool,
    /// When it was made (RFC 3339, UTC).
    pub created_at: String,
}

impl ToolOutput for PushRuleView {}

impl From<push_rules::PushRule> for PushRuleView {
    fn from(r: push_rules::PushRule) -> Self {
        PushRuleView {
            id: r.id,
            repository_id: r.repository.map(|id| id.get()),
            name: Untrusted::new(r.name),
            ref_glob: Untrusted::new(r.ref_glob),
            actions: r.actions.iter().map(|a| a.as_str().to_owned()).collect(),
            require_push_option: r.require_push_option,
            message: Untrusted::new(r.message),
            active: r.active,
            created_at: r.created_at.to_string(),
        }
    }
}

async fn create_push_rule(call: ToolCall, input: CreatePushRuleInput) -> Result<PushRuleView, ToolError> {
    let actions = input
        .actions
        .iter()
        .map(|a| RuleAction::parse(a).ok_or_else(|| ToolError::invalid("actions", cove_core::codes::UNKNOWN)))
        .collect::<Result<Vec<_>, _>>()?;
    let rule = push_rules::create_push_rule(
        call.ctx(),
        call.actor(),
        CreatePushRule {
            repository: input.repository.map(RepoRef::from),
            name: input.name,
            ref_glob: input.ref_glob,
            actions,
            require_push_option: input.require_push_option,
            message: input.message,
        },
    )
    .await?;
    Ok(rule.into())
}

async fn list_push_rules(
    call: ToolCall,
    input: ListPushRulesInput,
) -> Result<Listing<PushRuleView>, ToolError> {
    let repository = input.repository.map(RepoRef::from);
    call.page(
        input.cursor,
        input.limit,
        |page| push_rules::list_push_rules(call.ctx(), call.actor(), repository.clone(), page),
        PushRuleView::from,
    )
    .await
}

async fn delete_push_rule(call: ToolCall, input: DeletePushRuleInput) -> Result<HookDeleted, ToolError> {
    let rule = push_rules::get_push_rule(call.ctx(), call.actor(), input.rule).await?;
    check_confirm(&input.confirm, &rule.ref_glob)?;
    push_rules::delete_push_rule(call.ctx(), call.actor(), input.rule).await?;
    Ok(HookDeleted {
        id: input.rule,
        message: "The push rule is deleted.".to_owned(),
    })
}
