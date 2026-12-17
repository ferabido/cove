//! Deciding whether a reference may change: [`check_ref_change`] and its explaining twin.

use cove_store::ids::{ProtectionRuleId, RepoId, UserId};
use cove_store::protection as store;
use serde::Serialize;

use super::rules::{Allowed, ProtectionRule, RuleKind, load_rules, select_rule};
use super::{AllowRole, codes};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::repos::{self, RepoAccess, RepoRef};

/// What a change does to a reference, as far as the rules care.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushAction {
    /// The reference is created.
    Create,
    /// The reference moves forward (the old value is an ancestor of the new one), or a tag is replaced.
    Update,
    /// The reference moves to a commit that does not contain the old one.
    ForceUpdate,
    /// The reference is deleted.
    Delete,
}

/// Why a change is refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Refusal {
    /// A conflict code of [`codes`](super::codes).
    pub code: &'static str,
    /// The rule that decided.
    pub rule: ProtectionRuleId,
    /// Its pattern.
    pub pattern: String,
}

impl Refusal {
    /// The error the services return.
    #[must_use]
    pub fn error(&self) -> Error {
        Error::conflict(self.code)
    }

    /// A sentence for the client of a push (English; interfaces with a language translate the code).
    #[must_use]
    pub fn sentence(&self, reference: &str) -> String {
        let what = match self.code {
            codes::PUSH_RESTRICTED => "only users on the push list may push to it",
            codes::PULL_REQUEST_REQUIRED => "changes must arrive through a pull request",
            codes::FORCE_PUSH_BLOCKED => "force pushes are not allowed",
            codes::DELETION_BLOCKED => "it cannot be deleted",
            codes::PROTECTED_TAG => "only users on its list and administrators may change the tag",
            _ => "the change is not allowed",
        };
        format!(
            "{reference} is protected by the rule '{}': {what} ({})",
            self.pattern, self.code
        )
    }
}

/// Who acts, as far as the rules care.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Standing {
    /// The user (none for a deploy key and `System`).
    pub(crate) user: Option<UserId>,
    /// An administrator of the repository or of the instance.
    pub(crate) admin: bool,
    /// The server itself: never bound by rules.
    pub(crate) system: bool,
}

/// The standing of `actor` on `repo`.
///
/// Errors: what [`repos::repository_for_git`] answers for an actor without access.
pub(crate) async fn standing(ctx: &Ctx, actor: &Actor, repo: RepoId) -> Result<Standing, Error> {
    match actor {
        Actor::System => Ok(Standing {
            user: None,
            admin: true,
            system: true,
        }),
        Actor::DeployKey(_) => Ok(Standing {
            user: None,
            admin: false,
            system: false,
        }),
        Actor::Anonymous => Err(Error::Unauthenticated),
        Actor::User(_) | Actor::Token(_) => {
            let repository = repos::repository_for_git(ctx, actor, RepoRef::Id(repo), false).await?;
            Ok(Standing {
                user: actor.user_id(),
                admin: repository.permission == RepoAccess::Admin,
                system: false,
            })
        }
    }
}

/// Whether the actor is in the list.
pub(crate) async fn in_list(ctx: &Ctx, who: &Standing, list: &Allowed) -> Result<bool, Error> {
    if who.system {
        return Ok(true);
    }
    if list.has_role(AllowRole::Write) || (list.has_role(AllowRole::Admin) && who.admin) {
        return Ok(true);
    }
    let Some(user) = who.user else {
        return Ok(false);
    };
    if list.users.iter().any(|u| u.id == user) {
        return Ok(true);
    }
    let teams: Vec<_> = list.teams.iter().map(|t| t.id).collect();
    Ok(store::in_any_team(ctx.store().reader(), user, &teams).await?)
}

fn classify(reference: &str) -> Option<(RuleKind, &str)> {
    if let Some(name) = reference.strip_prefix("refs/heads/") {
        Some((RuleKind::Branch, name))
    } else {
        reference
            .strip_prefix("refs/tags/")
            .map(|name| (RuleKind::Tag, name))
    }
}

async fn decide(
    ctx: &Ctx,
    who: &Standing,
    rule: &ProtectionRule,
    action: PushAction,
) -> Result<Option<Refusal>, Error> {
    let refuse = |code: &'static str| {
        Some(Refusal {
            code,
            rule: rule.id,
            pattern: rule.pattern.clone(),
        })
    };
    if who.system || (who.admin && !rule.enforce_admins) {
        return Ok(None);
    }
    match rule.kind {
        RuleKind::Tag => {
            if in_list(ctx, who, &rule.push_allow).await? {
                Ok(None)
            } else {
                Ok(refuse(codes::PROTECTED_TAG))
            }
        }
        RuleKind::Branch => {
            if action == PushAction::Delete && !rule.allow_deletion {
                return Ok(refuse(codes::DELETION_BLOCKED));
            }
            if action == PushAction::ForceUpdate && !rule.allow_force_push {
                return Ok(refuse(codes::FORCE_PUSH_BLOCKED));
            }
            let open = !(rule.restrict_push || rule.require_pull_request);
            if open || in_list(ctx, who, &rule.push_allow).await? {
                Ok(None)
            } else if rule.require_pull_request {
                Ok(refuse(codes::PULL_REQUEST_REQUIRED))
            } else {
                Ok(refuse(codes::PUSH_RESTRICTED))
            }
        }
    }
}

/// The refusal for changing `reference`, `None` when the change is allowed or the reference is not
/// protected. A reference that is neither a branch nor a tag is never protected.
async fn evaluate(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    reference: &str,
    action: PushAction,
) -> Result<Option<Refusal>, Error> {
    let Some((kind, name)) = classify(reference) else {
        return Ok(None);
    };
    if matches!(actor, Actor::System) {
        return Ok(None);
    }
    let rules = load_rules(ctx, repo, kind).await?;
    let Some(rule) = select_rule(&rules, name) else {
        return Ok(None);
    };
    let who = standing(ctx, actor, repo).await?;
    decide(ctx, &who, rule, action).await
}

/// Checks a change of `reference` in `repo` by `actor` against the protection rules: the one function
/// every way of changing a reference calls (pushes, the code services, branch updates, `sync_fork`).
///
/// Errors: `Conflict` with a code of [`codes`](super::codes) (`push_restricted`, `pull_request_required`,
/// `force_push_blocked`, `deletion_blocked`, `protected_tag`), `NotFound`/`Forbidden` for an actor
/// without access.
pub async fn check_ref_change(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    reference: &str,
    action: PushAction,
) -> Result<(), Error> {
    match evaluate(ctx, actor, repo, reference, action).await? {
        None => Ok(()),
        Some(refusal) => Err(refusal.error()),
    }
}

/// The refusal of [`check_ref_change`] as data, for the push hook (which answers the client in words).
pub(crate) async fn refusal_of(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    reference: &str,
    action: PushAction,
) -> Result<Option<Refusal>, Error> {
    evaluate(ctx, actor, repo, reference, action).await
}

/// What [`explain_ref_change`] found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Explanation {
    /// The reference asked about.
    pub reference: String,
    /// A rule governs it.
    pub protected: bool,
    /// The change would be accepted.
    pub allowed: bool,
    /// Why not.
    pub refusal: Option<Refusal>,
}

/// Explains whether `actor` could make `action` on `reference`, without changing anything: the protection
/// rules as [`check_ref_change`] applies them (the actor's other permissions are not part of the answer).
/// Needs read access to the code.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `reference`.
pub async fn explain_ref_change(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    reference: &str,
    action: PushAction,
) -> Result<Explanation, Error> {
    if classify(reference).is_none_or(|(_, name)| name.is_empty()) {
        return Err(Error::invalid("reference", crate::error::codes::INVALID));
    }
    let repository = repos::repository_for_git(ctx, actor, repo, false).await?;
    let refusal = evaluate(ctx, actor, repository.id, reference, action).await?;
    let protected = match classify(reference) {
        Some((kind, name)) => {
            let rules = load_rules(ctx, repository.id, kind).await?;
            select_rule(&rules, name).is_some()
        }
        None => false,
    };
    Ok(Explanation {
        reference: reference.to_owned(),
        protected,
        allowed: refusal.is_none(),
        refusal,
    })
}

/// The pattern of the rule that requires signed commits for `reference` and binds `actor` (E20.7); `None`
/// when no such rule applies. The pre-receive hook then verifies the new commits of the push.
pub(crate) async fn signed_commits_rule(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    reference: &str,
) -> Result<Option<String>, Error> {
    let Some((RuleKind::Branch, name)) = classify(reference) else {
        return Ok(None);
    };
    if matches!(actor, Actor::System) {
        return Ok(None);
    }
    let rules = load_rules(ctx, repo, RuleKind::Branch).await?;
    let Some(rule) = select_rule(&rules, name) else {
        return Ok(None);
    };
    if !rule.require_signed_commits {
        return Ok(None);
    }
    let who = standing(ctx, actor, repo).await?;
    if who.system || (who.admin && !rule.enforce_admins) {
        return Ok(None);
    }
    Ok(Some(rule.pattern.clone()))
}
