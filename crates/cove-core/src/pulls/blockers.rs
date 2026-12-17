//! What stops a pull request from being merged under the protection rules of its base branch (E11.17,
//! E11.18; [`crate::protection`]).
//!
//! [`evaluate`] looks at the rule that governs the base branch: who may merge, the approvals (only those of
//! reviewers who may write count, stale ones too unless the rule dismisses them), live change requests, the
//! required status contexts of the head commit and whether the head contains the base tip. The blockers come
//! with the pull request ([`PullRequest::blockers`](super::PullRequest)) and are what a refused merge names.
//! An administrator who is not bound by the rule's `enforce_admins` may merge anyway with
//! `override_protection`; the merge then records the blockers it overrode in the timeline.

use cove_git::GitError;
use cove_store::ids::{IssueId, RepoId};
use cove_store::repos as repo_store;
use cove_store::users as user_store;
use serde::Serialize;

use super::reviews::{ReviewerState, summary_of};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::protection::{self, ProtectionRule, RuleKind, codes, matches_context};
use crate::repos::Unit;
use crate::repos::access::{self, Db, Wanted};
use crate::statuses::{CommitState, combined_status_of_commit};

/// One thing that stops a merge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
#[non_exhaustive]
pub enum MergeBlocker {
    /// Only the merge list of the rule may merge, and the actor is not on it.
    MergeRestricted,
    /// Fewer approvals than the rule requires.
    ApprovalsRequired {
        /// The approvals that count.
        have: u32,
        /// The approvals required.
        need: u32,
    },
    /// Reviewers asked for changes and the rule blocks on that.
    ChangesRequested {
        /// How many change requests stand.
        count: u32,
    },
    /// A required status context has no report for the head commit.
    StatusMissing {
        /// The pattern of the rule.
        context: String,
    },
    /// A required status context failed.
    StatusFailed {
        /// The reported context.
        context: String,
        /// Its state.
        state: String,
    },
    /// A required status context is not finished.
    StatusPending {
        /// The reported context.
        context: String,
        /// Its state.
        state: String,
    },
    /// The head does not contain the tip of the base branch.
    NotUpToDate,
    /// Groups of code owners (CODEOWNERS) that cover changed files have not approved (E11.29).
    CodeOwnerReviewRequired {
        /// How many groups wait.
        groups: u32,
        /// The owners of the first groups: user names and `organization/team` names.
        owners: Vec<String>,
    },
}

impl MergeBlocker {
    /// The conflict code a refused merge answers with.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::MergeRestricted => codes::MERGE_RESTRICTED,
            Self::ApprovalsRequired { .. } => codes::APPROVALS_REQUIRED,
            Self::ChangesRequested { .. } => codes::CHANGES_REQUESTED,
            Self::StatusMissing { .. } => codes::STATUS_MISSING,
            Self::StatusFailed { .. } => codes::STATUS_FAILED,
            Self::StatusPending { .. } => codes::STATUS_PENDING,
            Self::NotUpToDate => codes::NOT_UP_TO_DATE,
            Self::CodeOwnerReviewRequired { .. } => codes::CODE_OWNER_REVIEW_REQUIRED,
        }
    }
}

/// The protection of a pull request's base branch as it applies to one actor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MergeProtection {
    /// The rule that governs the base branch.
    pub(crate) rule: Option<ProtectionRule>,
    /// What stops the merge.
    pub(crate) blockers: Vec<MergeBlocker>,
}

impl MergeProtection {
    /// Whether the actor may merge past the blockers (an administrator the rule does not bind).
    pub(crate) fn may_override(&self, who: &protection::Standing) -> bool {
        self.rule
            .as_ref()
            .is_some_and(|rule| who.system || (who.admin && !rule.enforce_admins))
    }
}

/// The blockers of merging the pull request `issue` (head `head`, base branch `base_branch` at `base`) in
/// `repo`, for `actor`. No permission check: the callers have authorized the actor.
pub(crate) async fn evaluate(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    issue: IssueId,
    base_branch: &str,
    base: &str,
    head: &str,
) -> Result<MergeProtection, Error> {
    let rules = protection::load_rules(ctx, repo, RuleKind::Branch).await?;
    let Some(rule) = protection::select_rule(&rules, base_branch).cloned() else {
        return Ok(MergeProtection {
            rule: None,
            blockers: Vec::new(),
        });
    };
    let mut blockers = Vec::new();

    if rule.restrict_merge {
        let allowed = match protection::standing(ctx, actor, repo).await {
            Ok(who) => {
                who.system
                    || (who.admin && !rule.enforce_admins)
                    || protection::in_list(ctx, &who, &rule.merge_allow).await?
            }
            Err(_) => false,
        };
        if !allowed {
            blockers.push(MergeBlocker::MergeRestricted);
        }
    }

    if rule.required_approvals > 0 || rule.block_on_changes_requested {
        let summary = summary_of(ctx, issue, head).await?;
        if rule.required_approvals > 0 {
            let repo_row = repo_store::get(ctx.store().reader(), repo)
                .await?
                .ok_or(Error::NotFound)?;
            let mut have = 0u32;
            for reviewer in &summary.reviewers {
                if reviewer.state != ReviewerState::Approved
                    || (rule.dismiss_stale_approvals && reviewer.stale)
                {
                    continue;
                }
                let Some(user) = reviewer.reviewer.as_ref() else {
                    continue;
                };
                let is_admin = user_store::get(ctx.store().reader(), user.id)
                    .await?
                    .is_some_and(|row| row.is_admin);
                if access::user_may(
                    Db::Reader(ctx.store()),
                    &repo_row,
                    user.id,
                    is_admin,
                    Wanted::write(Unit::Code),
                )
                .await?
                {
                    have += 1;
                }
            }
            if have < rule.required_approvals {
                blockers.push(MergeBlocker::ApprovalsRequired {
                    have,
                    need: rule.required_approvals,
                });
            }
        }
        if rule.block_on_changes_requested && summary.changes_requested > 0 {
            blockers.push(MergeBlocker::ChangesRequested {
                count: summary.changes_requested,
            });
        }
    }

    if rule.require_code_owner_reviews {
        let waiting = super::codeowners::waiting_groups(
            ctx,
            actor,
            repo,
            issue,
            base,
            head,
            rule.dismiss_stale_approvals,
        )
        .await?;
        if !waiting.is_empty() {
            let mut owners: Vec<String> = Vec::new();
            for group in &waiting {
                for name in group.users.iter().chain(group.teams.iter()) {
                    if !owners.contains(name) && owners.len() < 10 {
                        owners.push(name.clone());
                    }
                }
            }
            blockers.push(MergeBlocker::CodeOwnerReviewRequired {
                groups: u32::try_from(waiting.len()).unwrap_or(u32::MAX),
                owners,
            });
        }
    }

    if !rule.required_contexts.is_empty() {
        let combined = combined_status_of_commit(ctx, repo, head).await?;
        for pattern in &rule.required_contexts {
            let matching: Vec<_> = combined
                .statuses
                .iter()
                .filter(|s| matches_context(pattern, &s.context))
                .collect();
            if matching.is_empty() {
                blockers.push(MergeBlocker::StatusMissing {
                    context: pattern.clone(),
                });
            }
            for status in matching {
                match status.state {
                    CommitState::Success | CommitState::Skipped => {}
                    CommitState::Pending | CommitState::Running => {
                        blockers.push(MergeBlocker::StatusPending {
                            context: status.context.clone(),
                            state: status.state.as_str().to_owned(),
                        });
                    }
                    CommitState::Error | CommitState::Failure | CommitState::Warning => {
                        blockers.push(MergeBlocker::StatusFailed {
                            context: status.context.clone(),
                            state: status.state.as_str().to_owned(),
                        });
                    }
                }
            }
        }
    }

    if rule.require_up_to_date && base != head {
        let contains = match ctx
            .repos()
            .is_ancestor_of(
                repo.get(),
                base,
                head,
                library_deadline(std::time::Duration::from_secs(30)),
            )
            .await
        {
            Ok(contains) => contains,
            Err(GitError::RevisionNotFound) => false,
            Err(e) => {
                return Err(crate::code::git_error(
                    repo,
                    "check whether a head is up to date",
                    e,
                ));
            }
        };
        if !contains {
            blockers.push(MergeBlocker::NotUpToDate);
        }
    }

    Ok(MergeProtection {
        rule: Some(rule),
        blockers,
    })
}

/// What [`explain_merge`] found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MergeExplanation {
    /// The rule that governs the base branch, if any.
    pub rule: Option<cove_store::ids::ProtectionRuleId>,
    /// Its pattern.
    pub pattern: Option<String>,
    /// What stops the merge for this actor (empty: the rules let it through).
    pub blockers: Vec<MergeBlocker>,
    /// The actor could merge past the blockers with `override_protection`.
    pub may_override: bool,
}

/// Explains what the protection rules say about merging the pull request now, for `actor`, without changing
/// anything. Needs read access to the pull request.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn explain_merge(
    ctx: &Ctx,
    actor: &Actor,
    pull: crate::issues::IssueRef,
) -> Result<MergeExplanation, Error> {
    let pull = super::get_pull_request(ctx, actor, pull).await?;
    let repo = pull.issue.repository;
    let guarded = evaluate(
        ctx,
        actor,
        repo,
        pull.issue.id,
        &pull.base_branch,
        &pull.base_commit,
        &pull.head_commit,
    )
    .await?;
    let may_override = match protection::standing(ctx, actor, repo).await {
        Ok(who) => guarded.may_override(&who),
        Err(_) => false,
    };
    Ok(MergeExplanation {
        rule: guarded.rule.as_ref().map(|r| r.id),
        pattern: guarded.rule.as_ref().map(|r| r.pattern.clone()),
        blockers: guarded.blockers,
        may_override,
    })
}
