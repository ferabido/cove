//! Protected branches and tags (E11.16 to E11.19; developer documentation `docs/dev/protection.md`).
//!
//! A repository has **rules** by glob pattern, for branches and for tags. A rule says who may push
//! directly, whether force pushes and deletions are allowed, and what merging a pull request into a
//! matching branch needs (approvals, no change request, status checks, an up-to-date head, a list of who
//! merges). The rules are enforced in one place, [`check_ref_change`], which every way of changing a reference calls:
//!
//! | Path | Where |
//! |---|---|
//! | `git push` over HTTP and SSH | the in-process `pre_receive` hook (`git_receive`), with force detection on the pushed objects |
//! | commits, patches, branch and tag services (MCP, web, API) | `code_write::protect` |
//! | merging a pull request | `pulls::merge_pull_request` ([`crate::pulls::MergeBlocker`]) |
//! | updating the head branch of a pull request | `code_write::protect` |
//! | `sync_fork` (M15) | call [`check_ref_change`] |
//!
//! # Precedence
//!
//! One rule governs a reference: among the rules of its kind whose pattern matches, the most specific
//! one. A pattern without wildcards beats any with one; then the longer literal part wins; then the older
//! rule. Rules do not add up.
//!
//! # Patterns
//!
//! A glob over the short name: `*` stands for any characters except `/`, `**` for any characters, `?` for
//! one character other than `/`. Status contexts are matched with `*` for any characters (they contain
//! `/` by habit: `ci/*`).
//!
//! # Who is bound
//!
//! `System` is never bound. An administrator of the repository (or of the instance) is bound only when the
//! rule has `enforce_admins`. Everyone else follows the rule; a list entry is a user, a team of the owning
//! organization or a role (`write`: everyone who may write, `admin`: administrators).
//!
//! # Branch rules
//!
//! - **Direct changes** (push, commit service, branch service): allowed without `restrict_push` and
//!   `require_pull_request`; with either, only for the push list. The refusal is `pull_request_required`
//!   (when the rule requires them) or `push_restricted`.
//! - **Force pushes** are refused unless `allow_force_push` (`force_push_blocked`), **deletions** unless
//!   `allow_deletion` (`deletion_blocked`), also for the push list.
//! - **Merging** a pull request into the branch is not a direct change. [`crate::pulls::merge_pull_request`]
//!   refuses with the first blocker unless an administrator who is not bound by `enforce_admins` passes
//!   `override_protection`; the override is recorded in the timeline of the pull request.
//!
//! # Tag rules
//!
//! A protected tag can be created, moved and deleted only by the push list and the administrators
//! (`protected_tag`); an empty list leaves it to the administrators.

mod check;
mod glob;
mod rules;

pub(crate) use check::signed_commits_rule;
pub use check::{Explanation, PushAction, Refusal, check_ref_change, explain_ref_change};
pub(crate) use check::{Standing, in_list, refusal_of, standing};
pub(crate) use glob::matches_context;
pub use glob::pattern_matches;
pub use rules::{
    AllowList, AllowRole, Allowed, AllowedTeam, AllowedUser, CreateProtectionRule, ListProtectionRules,
    ProtectionRule, RuleKind, UpdateProtectionRule, create_protection_rule, delete_protection_rule,
    get_protection_rule, list_protection_rules, update_protection_rule,
};
pub(crate) use rules::{load_rules, select_rule};

/// Conflict codes of the protection rules, besides the general ones of [`crate::codes`].
pub mod codes {
    /// Only the push list may push to the branch directly (`restrict_push`).
    pub const PUSH_RESTRICTED: &str = "push_restricted";
    /// Changes to the branch arrive through a pull request (`require_pull_request`).
    pub const PULL_REQUEST_REQUIRED: &str = "pull_request_required";
    /// The branch does not allow force pushes.
    pub const FORCE_PUSH_BLOCKED: &str = "force_push_blocked";
    /// The branch cannot be deleted.
    pub const DELETION_BLOCKED: &str = "deletion_blocked";
    /// The tag is protected: only its list and the administrators change it.
    pub const PROTECTED_TAG: &str = "protected_tag";
    /// Only the merge list may merge into the branch.
    pub const MERGE_RESTRICTED: &str = "merge_restricted";
    /// The pull request lacks approvals.
    pub const APPROVALS_REQUIRED: &str = "approvals_required";
    /// A reviewer asked for changes.
    pub const CHANGES_REQUESTED: &str = "changes_requested";
    /// A required status context has no report.
    pub const STATUS_MISSING: &str = "status_missing";
    /// A required status context failed.
    pub const STATUS_FAILED: &str = "status_failed";
    /// A required status context is not finished.
    pub const STATUS_PENDING: &str = "status_pending";
    /// The head does not contain the base tip.
    pub const NOT_UP_TO_DATE: &str = "not_up_to_date";
    /// Code owners (CODEOWNERS) of the changed files have not approved (E11.29).
    pub const CODE_OWNER_REVIEW_REQUIRED: &str = "code_owner_review_required";
    /// A rule with this pattern exists.
    pub const RULE_EXISTS: &str = "rule_exists";
    /// The repository has the most rules a repository may have.
    pub const TOO_MANY_RULES: &str = "too_many_rules";
    /// The override of a merge is not allowed for this actor or rule.
    pub const OVERRIDE_NOT_ALLOWED: &str = "override_not_allowed";
}

/// The most rules of one kind a repository may have.
pub const RULES_MAX: u32 = 100;
/// The longest pattern.
pub const PATTERN_MAX_LEN: usize = 255;
/// The most entries in a list of users, teams and roles.
pub const ALLOW_MAX: usize = 100;
/// The most required contexts of a rule.
pub const CONTEXTS_MAX: usize = 50;
/// The most approvals a rule may require.
pub const APPROVALS_MAX: u32 = 20;
