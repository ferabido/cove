//! The security log (E20.2) as tools: `list_security_log` (your own, toolset `users`),
//! `list_organization_security_log` (owners of an organization, toolset `organizations`) and
//! `list_instance_security_log` (administrators, toolset `admin`). The rules, the permissions and the
//! list of recorded kinds are in `cove_core::security_log`; the tools translate.

use cove_core::security_log::{self, Outcome, SecurityEntry, SecurityLogQuery};
use cove_core::{Access, ActorRef, Scope, ScopeCategory, Timestamp, codes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::orgs::OrgArg;

/// The most bytes of one entry's details in a listing.
const DETAILS_MAX_BYTES: usize = 1024;

/// `list_security_log`.
pub const LIST_SECURITY_LOG: ToolSpec = ToolSpec {
    name: "list_security_log",
    title: "List your security log",
    description: "List the security log of your own account, newest first, one page at a time: sign-ins (also failed ones), changes of password and tokens, applications and sessions, and what other people did to your account or in your name (added to a team, made a collaborator). Each entry has a kind, an outcome (ok, failed, blocked), the actor, the client address when known and a few facts. Filter by kind, outcome and a time range (since inclusive, until exclusive, RFC 3339).",
    toolset: "users",
    effect: Effect::Read,
    open_world: false,
    scopes: &[Scope::Category(Access::Read, ScopeCategory::User)],
    budget: Budget::DEFAULT,
};

/// `list_organization_security_log`.
pub const LIST_ORGANIZATION_SECURITY_LOG: ToolSpec = ToolSpec {
    name: "list_organization_security_log",
    title: "List the security log of an organization",
    description: "List the security log of an organization, newest first, one page at a time: changes of the organization, its teams, memberships, repository permissions and transfers. Owners of the organization and administrators only. Filters as in list_security_log.",
    toolset: "organizations",
    effect: Effect::Read,
    open_world: false,
    scopes: &[Scope::Category(Access::Read, ScopeCategory::Organization)],
    budget: Budget::DEFAULT,
};

/// `list_instance_security_log`.
pub const LIST_INSTANCE_SECURITY_LOG: ToolSpec = ToolSpec {
    name: "list_instance_security_log",
    title: "List the security log of the instance",
    description: "List the security log of the whole instance, newest first, one page at a time: every sign-in (also failed and blocked ones), change of password, token, permission and membership, deletion, transfer and administrative action. Administrators only. Filters as in list_security_log.",
    toolset: "admin",
    effect: Effect::Read,
    open_world: false,
    scopes: &[Scope::Category(Access::Read, ScopeCategory::Admin)],
    budget: Budget::DEFAULT,
};

/// Adds the tools of the security log.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_SECURITY_LOG, list_security_log)
        .add(LIST_ORGANIZATION_SECURITY_LOG, list_organization_security_log)
        .add(LIST_INSTANCE_SECURITY_LOG, list_instance_security_log);
}

/// The outcome filter.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeArg {
    Ok,
    Failed,
    Blocked,
}

impl From<OutcomeArg> for Outcome {
    fn from(outcome: OutcomeArg) -> Outcome {
        match outcome {
            OutcomeArg::Ok => Outcome::Ok,
            OutcomeArg::Failed => Outcome::Failed,
            OutcomeArg::Blocked => Outcome::Blocked,
        }
    }
}

/// Input of `list_security_log` and `list_instance_security_log`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListSecurityLogInput {
    /// Only this kind, for example `auth.sign_in`, `token.created`, `user.password_changed`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Only this outcome.
    #[serde(default)]
    pub outcome: Option<OutcomeArg>,
    /// Only entries at or after this time (RFC 3339, for example 2026-12-13T00:00:00Z).
    #[serde(default)]
    pub since: Option<String>,
    /// Only entries before this time (RFC 3339).
    #[serde(default)]
    pub until: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most entries on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// Input of `list_organization_security_log`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListOrganizationSecurityLogInput {
    /// The organization: the name or the numeric id.
    pub organization: OrgArg,
    /// Only this kind, for example `team.member_added`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Only this outcome.
    #[serde(default)]
    pub outcome: Option<OutcomeArg>,
    /// Only entries at or after this time (RFC 3339).
    #[serde(default)]
    pub since: Option<String>,
    /// Only entries before this time (RFC 3339).
    #[serde(default)]
    pub until: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most entries on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// One entry of the log.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SecurityLogItem {
    /// The id; newer entries have larger ids.
    pub id: i64,
    /// When it happened (RFC 3339, UTC).
    pub at: String,
    /// The stable kind, for example `auth.sign_in`.
    pub kind: String,
    /// `ok`, `failed` or `blocked`.
    pub outcome: &'static str,
    /// Who did it: `user`, `token`, `anonymous` or `system`.
    pub actor: &'static str,
    /// The user behind the actor; absent for anonymous and system.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_user_id: Option<i64>,
    /// The id of the access token (never its value); absent unless the actor was a token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_id: Option<i64>,
    /// The account the entry is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject_user_id: Option<i64>,
    /// The organization it happened in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<i64>,
    /// The repository it is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<i64>,
    /// The client address, when the server knew it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// The facts of the entry as JSON text (it can hold names chosen by users, so it is data).
    pub details: Untrusted,
}

impl From<SecurityEntry> for SecurityLogItem {
    fn from(entry: SecurityEntry) -> SecurityLogItem {
        let (actor, actor_user_id, token_id) = match entry.actor {
            ActorRef::Anonymous => ("anonymous", None, None),
            ActorRef::System => ("system", None, None),
            ActorRef::User { user } => ("user", Some(user.get()), None),
            ActorRef::Token { user, token } => ("token", Some(user.get()), Some(token.get())),
            ActorRef::DeployKey { key } => ("deploy_key", None, Some(key.get())),
        };
        let details =
            serde_json::to_string(&Value::Object(entry.details)).unwrap_or_else(|_| "{}".to_owned());
        SecurityLogItem {
            id: entry.id,
            at: entry.at.to_string(),
            kind: entry.kind,
            outcome: entry.outcome.as_str(),
            actor,
            actor_user_id,
            token_id,
            subject_user_id: entry.subject.map(|u| u.get()),
            organization_id: entry.organization.map(|u| u.get()),
            repository_id: entry.repository.map(|r| r.get()),
            address: entry.address.map(|a| a.to_string()),
            details: Untrusted::bounded(&details, DETAILS_MAX_BYTES),
        }
    }
}

fn time(field: &'static str, text: Option<String>) -> Result<Option<Timestamp>, ToolError> {
    text.map(|text| {
        text.parse::<Timestamp>()
            .map_err(|_| ToolError::invalid(field, codes::INVALID))
    })
    .transpose()
}

fn query(
    kind: Option<String>,
    outcome: Option<OutcomeArg>,
    since: Option<String>,
    until: Option<String>,
) -> Result<SecurityLogQuery, ToolError> {
    Ok(SecurityLogQuery {
        kind,
        outcome: outcome.map(Outcome::from),
        since: time("since", since)?,
        until: time("until", until)?,
    })
}

async fn list_security_log(
    call: ToolCall,
    input: ListSecurityLogInput,
) -> Result<Listing<SecurityLogItem>, ToolError> {
    let q = query(input.kind, input.outcome, input.since, input.until)?;
    call.page(
        input.cursor,
        input.limit,
        |page| security_log::list_own_security_log(call.ctx(), call.actor(), q.clone(), page),
        SecurityLogItem::from,
    )
    .await
}

async fn list_instance_security_log(
    call: ToolCall,
    input: ListSecurityLogInput,
) -> Result<Listing<SecurityLogItem>, ToolError> {
    let q = query(input.kind, input.outcome, input.since, input.until)?;
    call.page(
        input.cursor,
        input.limit,
        |page| security_log::list_instance_security_log(call.ctx(), call.actor(), q.clone(), page),
        SecurityLogItem::from,
    )
    .await
}

async fn list_organization_security_log(
    call: ToolCall,
    input: ListOrganizationSecurityLogInput,
) -> Result<Listing<SecurityLogItem>, ToolError> {
    let org = cove_core::orgs::OrgRef::from(input.organization);
    let q = query(input.kind, input.outcome, input.since, input.until)?;
    call.page(
        input.cursor,
        input.limit,
        |page| {
            security_log::list_organization_security_log(
                call.ctx(),
                call.actor(),
                org.clone(),
                q.clone(),
                page,
            )
        },
        SecurityLogItem::from,
    )
    .await
}
