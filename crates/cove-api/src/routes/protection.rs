//! Branch protection: `/repos/{owner}/{repo}/branch_protections`.
//!
//! Gitea's rule and ferabido-cove's rule (`cove_core::protection`) are the same idea in different words; the
//! mapping is in [`rule_json`] and [`Mapped`]. What cove has no counterpart for (signed commits, file
//! patterns, whitelists of approvals, official review requests, push allow-lists of deploy keys) is
//! refused with `422` when a request switches it on, so that no client believes a protection exists that
//! does not.

use axum::extract::{Path, State};
use cove_core::PageRequest;
use cove_core::protection::{
    self, AllowList, CreateProtectionRule, ListProtectionRules, ProtectionRule, RuleKind,
    UpdateProtectionRule,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::time;
use crate::params::json_body;
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/branch_protections", list);
    routes.post("/repos/{owner}/{repo}/branch_protections", create);
    routes.get("/repos/{owner}/{repo}/branch_protections/{name}", get_one);
    routes.patch("/repos/{owner}/{repo}/branch_protections/{name}", edit);
    routes.delete("/repos/{owner}/{repo}/branch_protections/{name}", delete_one);
}

/// Gitea's `BranchProtection`.
fn rule_json(rule: &ProtectionRule) -> Value {
    let names = |users: &[protection::AllowedUser]| users.iter().map(|u| u.name.clone()).collect::<Vec<_>>();
    let teams = |teams: &[protection::AllowedTeam]| teams.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    let push_listed = rule.restrict_push;
    json!({
        "branch_name": rule.pattern,
        "rule_name": rule.pattern,
        "priority": 0,
        "enable_push": !rule.require_pull_request,
        "enable_push_whitelist": push_listed && !rule.require_pull_request,
        "push_whitelist_usernames": names(&rule.push_allow.users),
        "push_whitelist_teams": teams(&rule.push_allow.teams),
        "push_whitelist_deploy_keys": false,
        "enable_force_push": rule.allow_force_push,
        "enable_force_push_allowlist": false,
        "force_push_allowlist_usernames": [],
        "force_push_allowlist_teams": [],
        "force_push_allowlist_deploy_keys": false,
        "enable_merge_whitelist": rule.restrict_merge,
        "merge_whitelist_usernames": names(&rule.merge_allow.users),
        "merge_whitelist_teams": teams(&rule.merge_allow.teams),
        "enable_status_check": !rule.required_contexts.is_empty(),
        "status_check_contexts": rule.required_contexts,
        "required_approvals": rule.required_approvals,
        "enable_approvals_whitelist": false,
        "approvals_whitelist_username": [],
        "approvals_whitelist_teams": [],
        "block_on_rejected_reviews": rule.block_on_changes_requested,
        "block_on_official_review_requests": false,
        "block_on_outdated_branch": rule.require_up_to_date,
        "dismiss_stale_approvals": rule.dismiss_stale_approvals,
        "ignore_stale_approvals": false,
        "require_signed_commits": rule.require_signed_commits,
        "protected_file_patterns": "",
        "unprotected_file_patterns": "",
        "block_admin_merge_override": rule.enforce_admins,
        "created_at": time(rule.created_at),
        "updated_at": time(rule.updated_at),
    })
}

/// The fields of Gitea's create and edit options (every one optional; the create option needs a name).
#[derive(Deserialize, Default)]
#[serde(default)]
struct Option_ {
    branch_name: Option<String>,
    rule_name: Option<String>,
    enable_push: Option<bool>,
    enable_push_whitelist: Option<bool>,
    push_whitelist_usernames: Option<Vec<String>>,
    push_whitelist_teams: Option<Vec<String>>,
    enable_force_push: Option<bool>,
    enable_merge_whitelist: Option<bool>,
    merge_whitelist_usernames: Option<Vec<String>>,
    merge_whitelist_teams: Option<Vec<String>>,
    enable_status_check: Option<bool>,
    status_check_contexts: Option<Vec<String>>,
    required_approvals: Option<u32>,
    block_on_rejected_reviews: Option<bool>,
    block_on_outdated_branch: Option<bool>,
    dismiss_stale_approvals: Option<bool>,
    block_admin_merge_override: Option<bool>,
    require_signed_commits: Option<bool>,
    // Accepted only when they do nothing.
    enable_approvals_whitelist: Option<bool>,
    block_on_official_review_requests: Option<bool>,
    ignore_stale_approvals: Option<bool>,
    enable_force_push_allowlist: Option<bool>,
    force_push_allowlist_deploy_keys: Option<bool>,
    push_whitelist_deploy_keys: Option<bool>,
    protected_file_patterns: Option<String>,
    unprotected_file_patterns: Option<String>,
}

impl Option_ {
    /// Refuses what cove cannot do.
    fn check_supported(&self) -> ApiResult<()> {
        let on = |flag: &Option<bool>| flag.unwrap_or(false);
        let text = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.is_empty());
        for (field, bad) in [
            ("enable_approvals_whitelist", on(&self.enable_approvals_whitelist)),
            (
                "block_on_official_review_requests",
                on(&self.block_on_official_review_requests),
            ),
            ("ignore_stale_approvals", on(&self.ignore_stale_approvals)),
            (
                "enable_force_push_allowlist",
                on(&self.enable_force_push_allowlist),
            ),
            (
                "force_push_allowlist_deploy_keys",
                on(&self.force_push_allowlist_deploy_keys),
            ),
            ("push_whitelist_deploy_keys", on(&self.push_whitelist_deploy_keys)),
            ("protected_file_patterns", text(&self.protected_file_patterns)),
            ("unprotected_file_patterns", text(&self.unprotected_file_patterns)),
        ] {
            if bad {
                return Err(ApiError::invalid(field, "unsupported"));
            }
        }
        Ok(())
    }

    fn name(&self) -> Option<String> {
        self.rule_name
            .clone()
            .filter(|n| !n.is_empty())
            .or_else(|| self.branch_name.clone().filter(|n| !n.is_empty()))
    }

    fn push_list(&self) -> Option<AllowList> {
        (self.push_whitelist_usernames.is_some() || self.push_whitelist_teams.is_some()).then(|| AllowList {
            users: self.push_whitelist_usernames.clone().unwrap_or_default(),
            teams: self.push_whitelist_teams.clone().unwrap_or_default(),
            roles: Vec::new(),
        })
    }

    fn merge_list(&self) -> Option<AllowList> {
        (self.merge_whitelist_usernames.is_some() || self.merge_whitelist_teams.is_some()).then(|| {
            AllowList {
                users: self.merge_whitelist_usernames.clone().unwrap_or_default(),
                teams: self.merge_whitelist_teams.clone().unwrap_or_default(),
                roles: Vec::new(),
            }
        })
    }

    /// `(require_pull_request, restrict_push)` from `enable_push` and `enable_push_whitelist`.
    fn push_mode(&self) -> (Option<bool>, Option<bool>) {
        match (self.enable_push, self.enable_push_whitelist) {
            (Some(false), _) => (Some(true), Some(false)),
            (Some(true), Some(whitelist)) => (Some(false), Some(whitelist)),
            (Some(true), None) => (Some(false), Some(false)),
            (None, Some(whitelist)) => (None, Some(whitelist)),
            (None, None) => (None, None),
        }
    }
}

/// Every rule of the repository (at most [`protection::RULES_MAX`]).
async fn all_rules(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
) -> ApiResult<Vec<ProtectionRule>> {
    let page = protection::list_protection_rules(
        &api.ctx,
        actor,
        ListProtectionRules {
            repo: repo_ref(owner.to_owned(), repo.to_owned()),
            kind: Some(RuleKind::Branch),
            page: PageRequest::first().with_limit(PageRequest::MAX_LIMIT),
        },
    )
    .await?;
    Ok(page.items)
}

async fn find(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
    name: &str,
) -> ApiResult<ProtectionRule> {
    all_rules(api, actor, owner, repo)
        .await?
        .into_iter()
        .find(|rule| rule.pattern == name)
        .ok_or_else(ApiError::not_found)
}

/// `GET /repos/{owner}/{repo}/branch_protections`: all rules for branches (not paged, as in Gitea).
async fn list(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    let rules = all_rules(&api, &actor, &owner, &repo).await?;
    Ok(json(&rules.iter().map(rule_json).collect::<Vec<_>>()))
}

/// `POST /repos/{owner}/{repo}/branch_protections`.
async fn create(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: Option_ = json_body(&body)?;
    input.check_supported()?;
    let name = input
        .name()
        .ok_or_else(|| ApiError::invalid("rule_name", "required"))?;
    let mut rule = CreateProtectionRule::new(repo_ref(owner, repo), RuleKind::Branch, name);
    let (require_pull_request, restrict_push) = input.push_mode();
    rule.require_pull_request = require_pull_request.unwrap_or(false);
    rule.restrict_push = restrict_push.unwrap_or(false);
    rule.allow_force_push = input.enable_force_push.unwrap_or(false);
    rule.restrict_merge = input.enable_merge_whitelist.unwrap_or(false);
    if input.enable_status_check.unwrap_or(false) {
        rule.required_contexts = input.status_check_contexts.clone().unwrap_or_default();
    }
    rule.required_approvals = input.required_approvals.unwrap_or(0);
    rule.block_on_changes_requested = input.block_on_rejected_reviews.unwrap_or(false);
    rule.require_up_to_date = input.block_on_outdated_branch.unwrap_or(false);
    rule.dismiss_stale_approvals = input.dismiss_stale_approvals.unwrap_or(false);
    rule.enforce_admins = input.block_admin_merge_override.unwrap_or(false);
    rule.require_signed_commits = input.require_signed_commits.unwrap_or(false);
    rule.push_allow = input.push_list().unwrap_or_default();
    rule.merge_allow = input.merge_list().unwrap_or_default();
    let made = protection::create_protection_rule(&api.ctx, &actor, rule).await?;
    Ok(created(&rule_json(&made)))
}

/// `GET /repos/{owner}/{repo}/branch_protections/{name}`.
async fn get_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    Ok(json(&rule_json(&find(&api, &actor, &owner, &repo, &name).await?)))
}

/// `PATCH /repos/{owner}/{repo}/branch_protections/{name}`: what is absent stays.
async fn edit(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: Option_ = json_body(&body)?;
    input.check_supported()?;
    let current = find(&api, &actor, &owner, &repo, &name).await?;
    let (require_pull_request, restrict_push) = input.push_mode();
    let contexts = match (input.enable_status_check, &input.status_check_contexts) {
        (Some(false), _) => Some(Vec::new()),
        (_, Some(list)) => Some(list.clone()),
        _ => None,
    };
    let changed = protection::update_protection_rule(
        &api.ctx,
        &actor,
        UpdateProtectionRule {
            repo: Some(repo_ref(owner, repo)),
            rule: Some(current.id),
            pattern: input.name().filter(|n| *n != current.pattern),
            restrict_push,
            require_pull_request,
            allow_force_push: input.enable_force_push,
            allow_deletion: None,
            required_approvals: input.required_approvals,
            dismiss_stale_approvals: input.dismiss_stale_approvals,
            block_on_changes_requested: input.block_on_rejected_reviews,
            restrict_merge: input.enable_merge_whitelist,
            required_contexts: contexts,
            require_up_to_date: input.block_on_outdated_branch,
            enforce_admins: input.block_admin_merge_override,
            require_code_owner_reviews: None,
            require_signed_commits: input.require_signed_commits,
            push_allow: input.push_list(),
            merge_allow: input.merge_list(),
        },
    )
    .await?;
    Ok(json(&rule_json(&changed)))
}

/// `DELETE /repos/{owner}/{repo}/branch_protections/{name}`.
async fn delete_one(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    let current = find(&api, &actor, &owner, &repo, &name).await?;
    protection::delete_protection_rule(&api.ctx, &actor, repo_ref(owner, repo), current.id).await?;
    Ok(no_content())
}
