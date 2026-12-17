//! The rules: their types and the services that list, create, change and delete them.

use cove_store::Timestamp;
use cove_store::ids::{ProtectionRuleId, RepoId, TeamId, UserId};
use cove_store::protection::{self as store, AllowRow, NewAllow, RuleFields, RuleRow};
use cove_store::teams as team_store;
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use super::{ALLOW_MAX, APPROVALS_MAX, CONTEXTS_MAX, PATTERN_MAX_LEN, RULES_MAX, codes as protection_codes};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, RepositoryUpdated};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

const RULES_LIST: &str = "protection_rules";

/// What a rule protects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    /// Branches (`refs/heads/`).
    Branch,
    /// Tags (`refs/tags/`).
    Tag,
}

impl RuleKind {
    /// The stored name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::Tag => "tag",
        }
    }

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "branch" => Ok(Self::Branch),
            "tag" => Ok(Self::Tag),
            other => {
                tracing::error!(kind = other, "unknown protection rule kind in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// A role in a push or merge list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowRole {
    /// Everyone who may write to the repository.
    Write,
    /// The administrators of the repository.
    Admin,
}

impl AllowRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Admin => "admin",
        }
    }
}

/// A list as asked for: user names, team names (teams of the owning organization) and roles.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowList {
    /// Names of users.
    #[serde(default)]
    pub users: Vec<String>,
    /// Names of teams of the organization that owns the repository.
    #[serde(default)]
    pub teams: Vec<String>,
    /// Roles.
    #[serde(default)]
    pub roles: Vec<AllowRole>,
}

/// A user in a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct AllowedUser {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
}

/// A team in a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct AllowedTeam {
    /// The id.
    pub id: TeamId,
    /// The name.
    pub name: String,
}

/// A list as stored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Allowed {
    /// Users.
    pub users: Vec<AllowedUser>,
    /// Teams.
    pub teams: Vec<AllowedTeam>,
    /// Roles.
    pub roles: Vec<AllowRole>,
}

impl Allowed {
    fn from_rows<'a>(rows: impl Iterator<Item = &'a AllowRow>) -> Allowed {
        let mut list = Allowed::default();
        for row in rows {
            match row.subject.as_str() {
                "user" => {
                    if let (Some(id), Some(name)) = (row.user_id, row.user_name.clone()) {
                        list.users.push(AllowedUser { id, name });
                    }
                }
                "team" => {
                    if let (Some(id), Some(name)) = (row.team_id, row.team_name.clone()) {
                        list.teams.push(AllowedTeam { id, name });
                    }
                }
                _ => match row.role.as_deref() {
                    Some("admin") => list.roles.push(AllowRole::Admin),
                    Some("write") => list.roles.push(AllowRole::Write),
                    _ => {}
                },
            }
        }
        list
    }

    pub(crate) fn has_role(&self, role: AllowRole) -> bool {
        self.roles.contains(&role)
    }
}

/// A protection rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProtectionRule {
    /// The id.
    pub id: ProtectionRuleId,
    /// The repository.
    pub repository: RepoId,
    /// Branches or tags.
    pub kind: RuleKind,
    /// The glob.
    pub pattern: String,
    /// Only the push list pushes directly.
    pub restrict_push: bool,
    /// Changes arrive through pull requests; direct pushes only for the push list.
    pub require_pull_request: bool,
    /// Force pushes are allowed.
    pub allow_force_push: bool,
    /// The branch may be deleted.
    pub allow_deletion: bool,
    /// Approvals a merge needs.
    pub required_approvals: u32,
    /// Approvals about an earlier head do not count.
    pub dismiss_stale_approvals: bool,
    /// A live change request blocks the merge.
    pub block_on_changes_requested: bool,
    /// Only the merge list merges.
    pub restrict_merge: bool,
    /// Patterns of the status contexts that must be successful for the head commit.
    pub required_contexts: Vec<String>,
    /// The head must contain the tip of the base.
    pub require_up_to_date: bool,
    /// Administrators are bound as well.
    pub enforce_admins: bool,
    /// Every group of code owners (CODEOWNERS) that covers a changed file must approve before a merge.
    pub require_code_owner_reviews: bool,
    /// Every new commit of a push must carry a verified signature (E20.7); checked in pre-receive.
    pub require_signed_commits: bool,
    /// Who may push directly (branches), or change the tag (tags).
    pub push_allow: Allowed,
    /// Who may merge (branches).
    pub merge_allow: Allowed,
    /// Who made it.
    pub created_by: Option<UserId>,
    /// When.
    pub created_at: Timestamp,
    /// The last change.
    pub updated_at: Timestamp,
}

impl ProtectionRule {
    fn from_row(row: RuleRow, allows: &[AllowRow]) -> Result<Self, Error> {
        let of = |purpose: &str| {
            Allowed::from_rows(
                allows
                    .iter()
                    .filter(|a| a.rule_id == row.id && a.purpose == purpose),
            )
        };
        Ok(ProtectionRule {
            id: row.id,
            repository: row.repository_id,
            kind: RuleKind::from_db(&row.kind)?,
            required_approvals: u32::try_from(row.required_approvals).unwrap_or(0),
            required_contexts: row
                .required_contexts
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect(),
            push_allow: of("push"),
            merge_allow: of("merge"),
            pattern: row.pattern,
            restrict_push: row.restrict_push,
            require_pull_request: row.require_pull_request,
            allow_force_push: row.allow_force_push,
            allow_deletion: row.allow_deletion,
            dismiss_stale_approvals: row.dismiss_stale_approvals,
            block_on_changes_requested: row.block_on_changes_requested,
            restrict_merge: row.restrict_merge,
            require_up_to_date: row.require_up_to_date,
            enforce_admins: row.enforce_admins,
            require_code_owner_reviews: row.require_code_owner_reviews,
            require_signed_commits: row.require_signed_commits,
            created_by: row.created_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// All rules of a repository of one kind, with their lists, in id order (at most [`RULES_MAX`]).
pub(crate) async fn load_rules(
    ctx: &Ctx,
    repo: RepoId,
    kind: RuleKind,
) -> Result<Vec<ProtectionRule>, Error> {
    let rows = store::list(ctx.store().reader(), repo, Some(kind.as_str()), None, RULES_MAX).await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let allows = store::allows(ctx.store().reader(), repo).await?;
    rows.into_iter()
        .map(|row| ProtectionRule::from_row(row, &allows))
        .collect()
}

/// The rule that governs `name` (see the module documentation for the precedence).
pub(crate) fn select_rule<'a>(rules: &'a [ProtectionRule], name: &str) -> Option<&'a ProtectionRule> {
    rules
        .iter()
        .filter(|r| super::pattern_matches(&r.pattern, name))
        .max_by_key(|r| {
            (
                super::glob::specificity(&r.pattern),
                std::cmp::Reverse(r.id.get()),
            )
        })
}

// ---------------------------------------------------------------------------------------------------
// Inputs

/// Input of [`create_protection_rule`]. The fields besides `push_allow`, `enforce_admins` and `pattern`
/// belong to branch rules; for a tag rule they must stay at their defaults.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateProtectionRule {
    /// The repository (its admins).
    pub repo: RepoRef,
    /// Branches or tags.
    pub kind: RuleKind,
    /// The glob.
    pub pattern: String,
    /// See [`ProtectionRule`].
    pub restrict_push: bool,
    /// See [`ProtectionRule`].
    pub require_pull_request: bool,
    /// See [`ProtectionRule`].
    pub allow_force_push: bool,
    /// See [`ProtectionRule`].
    pub allow_deletion: bool,
    /// See [`ProtectionRule`].
    pub required_approvals: u32,
    /// See [`ProtectionRule`].
    pub dismiss_stale_approvals: bool,
    /// See [`ProtectionRule`]; on by default.
    pub block_on_changes_requested: bool,
    /// See [`ProtectionRule`].
    pub restrict_merge: bool,
    /// See [`ProtectionRule`].
    pub required_contexts: Vec<String>,
    /// See [`ProtectionRule`].
    pub require_up_to_date: bool,
    /// See [`ProtectionRule`].
    pub enforce_admins: bool,
    /// See [`ProtectionRule`].
    pub require_code_owner_reviews: bool,
    pub require_signed_commits: bool,
    /// Who may push directly (a tag rule: who may change the tag).
    pub push_allow: AllowList,
    /// Who may merge.
    pub merge_allow: AllowList,
}

impl CreateProtectionRule {
    /// A rule with the defaults: nothing restricted except what the defaults of a protected branch are
    /// (no force push, no deletion); a live change request blocks the merge.
    #[must_use]
    pub fn new(repo: RepoRef, kind: RuleKind, pattern: impl Into<String>) -> Self {
        Self {
            repo,
            kind,
            pattern: pattern.into(),
            restrict_push: false,
            require_pull_request: false,
            allow_force_push: false,
            allow_deletion: false,
            required_approvals: 0,
            dismiss_stale_approvals: false,
            block_on_changes_requested: true,
            restrict_merge: false,
            required_contexts: Vec::new(),
            require_up_to_date: false,
            enforce_admins: false,
            require_code_owner_reviews: false,
            require_signed_commits: false,
            push_allow: AllowList::default(),
            merge_allow: AllowList::default(),
        }
    }
}

/// Input of [`update_protection_rule`]: what is `None` stays.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct UpdateProtectionRule {
    /// The repository.
    pub repo: Option<RepoRef>,
    /// The rule.
    pub rule: Option<ProtectionRuleId>,
    /// A new pattern.
    pub pattern: Option<String>,
    /// See [`ProtectionRule`].
    pub restrict_push: Option<bool>,
    /// See [`ProtectionRule`].
    pub require_pull_request: Option<bool>,
    /// See [`ProtectionRule`].
    pub allow_force_push: Option<bool>,
    /// See [`ProtectionRule`].
    pub allow_deletion: Option<bool>,
    /// See [`ProtectionRule`].
    pub required_approvals: Option<u32>,
    /// See [`ProtectionRule`].
    pub dismiss_stale_approvals: Option<bool>,
    /// See [`ProtectionRule`].
    pub block_on_changes_requested: Option<bool>,
    /// See [`ProtectionRule`].
    pub restrict_merge: Option<bool>,
    /// Replaces the list.
    pub required_contexts: Option<Vec<String>>,
    /// See [`ProtectionRule`].
    pub require_up_to_date: Option<bool>,
    /// See [`ProtectionRule`].
    pub enforce_admins: Option<bool>,
    /// See [`ProtectionRule`].
    pub require_code_owner_reviews: Option<bool>,
    pub require_signed_commits: Option<bool>,
    /// Replaces the list.
    pub push_allow: Option<AllowList>,
    /// Replaces the list.
    pub merge_allow: Option<AllowList>,
}

/// Input of [`list_protection_rules`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListProtectionRules {
    /// The repository.
    pub repo: RepoRef,
    /// Only branch rules or only tag rules; `None`: both.
    pub kind: Option<RuleKind>,
    /// The page.
    pub page: PageRequest,
}

fn check_pattern(pattern: &str) -> Result<(), &'static str> {
    if pattern.trim().is_empty() {
        Err(codes::REQUIRED)
    } else if pattern.chars().count() > PATTERN_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if pattern != pattern.trim() || pattern.chars().any(char::is_control) || pattern.starts_with('/') {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

fn clean_contexts(list: &[String]) -> Result<Vec<String>, &'static str> {
    let mut out: Vec<String> = Vec::new();
    for item in list {
        let item = item.trim();
        if item.is_empty() || item.chars().count() > PATTERN_MAX_LEN || item.chars().any(char::is_control) {
            return Err(codes::INVALID);
        }
        if !out.iter().any(|o| o == item) {
            out.push(item.to_owned());
        }
    }
    if out.len() > CONTEXTS_MAX {
        return Err(codes::TOO_LONG);
    }
    Ok(out)
}

/// The settings a rule ends up with, before they are stored.
struct Settings {
    pattern: String,
    restrict_push: bool,
    require_pull_request: bool,
    allow_force_push: bool,
    allow_deletion: bool,
    required_approvals: u32,
    dismiss_stale_approvals: bool,
    block_on_changes_requested: bool,
    restrict_merge: bool,
    required_contexts: Vec<String>,
    require_up_to_date: bool,
    enforce_admins: bool,
    require_code_owner_reviews: bool,
    require_signed_commits: bool,
}

impl Settings {
    fn validate(&self, kind: RuleKind, v: &mut Validation) {
        v.check("pattern", check_pattern(&self.pattern));
        v.check(
            "required_approvals",
            if self.required_approvals > APPROVALS_MAX {
                Err(codes::OUT_OF_RANGE)
            } else {
                Ok(())
            },
        );
        if kind == RuleKind::Tag {
            let branch_only = [
                ("restrict_push", self.restrict_push),
                ("require_pull_request", self.require_pull_request),
                ("allow_force_push", self.allow_force_push),
                ("allow_deletion", self.allow_deletion),
                ("dismiss_stale_approvals", self.dismiss_stale_approvals),
                ("restrict_merge", self.restrict_merge),
                ("require_up_to_date", self.require_up_to_date),
                ("required_contexts", !self.required_contexts.is_empty()),
                ("required_approvals", self.required_approvals > 0),
                ("require_code_owner_reviews", self.require_code_owner_reviews),
                ("require_signed_commits", self.require_signed_commits),
            ];
            for (field, set) in branch_only {
                if set {
                    v.check(field, Err(codes::NOT_ALLOWED));
                }
            }
        }
    }

    fn fields<'a>(&'a self, kind: RuleKind, contexts: &'a str) -> RuleFields<'a> {
        RuleFields {
            kind: kind.as_str(),
            pattern: &self.pattern,
            restrict_push: self.restrict_push,
            require_pull_request: self.require_pull_request,
            allow_force_push: self.allow_force_push,
            allow_deletion: self.allow_deletion,
            required_approvals: i64::from(self.required_approvals),
            dismiss_stale_approvals: self.dismiss_stale_approvals,
            block_on_changes_requested: self.block_on_changes_requested,
            restrict_merge: self.restrict_merge,
            required_contexts: contexts,
            require_up_to_date: self.require_up_to_date,
            enforce_admins: self.enforce_admins,
            require_code_owner_reviews: self.require_code_owner_reviews,
            require_signed_commits: self.require_signed_commits,
        }
    }
}

/// A list resolved to ids, inside the transaction.
async fn resolve_list(
    uow: &mut crate::uow::UnitOfWork,
    owner: UserId,
    field: &'static str,
    list: &AllowList,
) -> Result<Vec<ResolvedEntry>, Error> {
    if list.users.len() + list.teams.len() + list.roles.len() > ALLOW_MAX {
        return Err(Error::invalid(field, codes::TOO_LONG));
    }
    let mut out: Vec<ResolvedEntry> = Vec::new();
    for name in &list.users {
        let row = user_store::get_by_lower_name(uow.tx(), &name.trim().to_ascii_lowercase())
            .await?
            .ok_or_else(|| Error::invalid(field, codes::UNKNOWN))?;
        let entry = ResolvedEntry::User(row.id);
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    for name in &list.teams {
        let row = team_store::get_by_lower_name(uow.tx(), owner, &name.trim().to_ascii_lowercase())
            .await?
            .ok_or_else(|| Error::invalid(field, codes::UNKNOWN))?;
        let entry = ResolvedEntry::Team(row.id);
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    for role in &list.roles {
        let entry = ResolvedEntry::Role(role.as_str());
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedEntry {
    User(UserId),
    Team(TeamId),
    Role(&'static str),
}

impl ResolvedEntry {
    fn new_allow(&self) -> NewAllow<'static> {
        match *self {
            Self::User(id) => NewAllow::User(id),
            Self::Team(id) => NewAllow::Team(id),
            Self::Role(role) => NewAllow::Role(role),
        }
    }
}

async fn store_list(
    uow: &mut crate::uow::UnitOfWork,
    rule: ProtectionRuleId,
    purpose: &str,
    entries: &[ResolvedEntry],
) -> Result<(), Error> {
    let allows: Vec<NewAllow<'static>> = entries.iter().map(ResolvedEntry::new_allow).collect();
    store::replace_allows(uow.tx(), rule, purpose, &allows).await?;
    Ok(())
}

async fn read_rule(
    tx: &mut cove_store::WriteTx,
    repo: RepoId,
    id: ProtectionRuleId,
) -> Result<ProtectionRule, Error> {
    let row = store::get(&mut *tx, repo, id).await?.ok_or(Error::NotFound)?;
    let allows = store::allows(tx, repo).await?;
    ProtectionRule::from_row(row, &allows)
}

fn announce(uow: &mut crate::uow::UnitOfWork, row: cove_store::repos::RepoRow) {
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        row.id,
        row.owner_id,
        row.name,
        None,
        vec!["protection"],
    )));
}

// ---------------------------------------------------------------------------------------------------
// Services

/// Creates a rule.
///
/// Who: the administrators of the repository (the settings unit), also while it is archived.
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `pattern`, `required_approvals`, the
/// branch-only fields of a tag rule (`not_allowed`), `push_allow` and `merge_allow` (`unknown` user or
/// team, `too_long`); `Conflict` `rule_exists` (the pattern is taken for the kind) and `too_many_rules`.
/// Publishes [`Event::RepositoryUpdated`] with `protection`.
pub async fn create_protection_rule(
    ctx: &Ctx,
    actor: &Actor,
    input: CreateProtectionRule,
) -> Result<ProtectionRule, Error> {
    let contexts = clean_contexts(&input.required_contexts);
    let settings = Settings {
        pattern: input.pattern.clone(),
        restrict_push: input.restrict_push,
        require_pull_request: input.require_pull_request,
        allow_force_push: input.allow_force_push,
        allow_deletion: input.allow_deletion,
        required_approvals: input.required_approvals,
        dismiss_stale_approvals: input.dismiss_stale_approvals,
        block_on_changes_requested: input.block_on_changes_requested,
        restrict_merge: input.restrict_merge,
        required_contexts: contexts.clone().unwrap_or_default(),
        require_up_to_date: input.require_up_to_date,
        enforce_admins: input.enforce_admins,
        require_code_owner_reviews: input.require_code_owner_reviews,
        require_signed_commits: input.require_signed_commits,
    };
    let mut v = Validation::new();
    settings.validate(input.kind, &mut v);
    v.check("required_contexts", contexts.map(|_| ()));
    v.finish()?;

    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repo_row = granted.into_row();
    let repo = repo_row.id;
    if store::count(uow.tx(), repo, input.kind.as_str()).await? >= i64::from(RULES_MAX) {
        return Err(Error::conflict(protection_codes::TOO_MANY_RULES));
    }
    let existing = store::list(uow.tx(), repo, Some(input.kind.as_str()), None, RULES_MAX).await?;
    if existing.iter().any(|r| r.pattern == settings.pattern) {
        return Err(Error::conflict(protection_codes::RULE_EXISTS));
    }
    let push = resolve_list(&mut uow, repo_row.owner_id, "push_allow", &input.push_allow).await?;
    let merge = resolve_list(&mut uow, repo_row.owner_id, "merge_allow", &input.merge_allow).await?;
    let joined = settings.required_contexts.join("\n");
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        repo,
        &settings.fields(input.kind, &joined),
        actor.user_id(),
        now,
    )
    .await?;
    store_list(&mut uow, id, "push", &push).await?;
    store_list(&mut uow, id, "merge", &merge).await?;
    let rule = read_rule(uow.tx(), repo, id).await?;
    announce(&mut uow, repo_row);
    uow.commit().await?;
    Ok(rule)
}

/// Changes a rule; what is `None` stays.
///
/// Errors: as [`create_protection_rule`], and `NotFound` (no such rule in the repository).
pub async fn update_protection_rule(
    ctx: &Ctx,
    actor: &Actor,
    input: UpdateProtectionRule,
) -> Result<ProtectionRule, Error> {
    let (Some(repo_ref), Some(rule_id)) = (input.repo.clone(), input.rule) else {
        return Err(Error::invalid("rule", codes::REQUIRED));
    };
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo_ref).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repo_row = granted.into_row();
    let repo = repo_row.id;
    let current = read_rule(uow.tx(), repo, rule_id).await?;
    let contexts = match &input.required_contexts {
        Some(list) => clean_contexts(list),
        None => Ok(current.required_contexts.clone()),
    };
    let settings = Settings {
        pattern: input.pattern.clone().unwrap_or_else(|| current.pattern.clone()),
        restrict_push: input.restrict_push.unwrap_or(current.restrict_push),
        require_pull_request: input.require_pull_request.unwrap_or(current.require_pull_request),
        allow_force_push: input.allow_force_push.unwrap_or(current.allow_force_push),
        allow_deletion: input.allow_deletion.unwrap_or(current.allow_deletion),
        required_approvals: input.required_approvals.unwrap_or(current.required_approvals),
        dismiss_stale_approvals: input
            .dismiss_stale_approvals
            .unwrap_or(current.dismiss_stale_approvals),
        block_on_changes_requested: input
            .block_on_changes_requested
            .unwrap_or(current.block_on_changes_requested),
        restrict_merge: input.restrict_merge.unwrap_or(current.restrict_merge),
        required_contexts: contexts.clone().unwrap_or_default(),
        require_up_to_date: input.require_up_to_date.unwrap_or(current.require_up_to_date),
        enforce_admins: input.enforce_admins.unwrap_or(current.enforce_admins),
        require_code_owner_reviews: input
            .require_code_owner_reviews
            .unwrap_or(current.require_code_owner_reviews),
        require_signed_commits: input
            .require_signed_commits
            .unwrap_or(current.require_signed_commits),
    };
    let mut v = Validation::new();
    settings.validate(current.kind, &mut v);
    v.check("required_contexts", contexts.map(|_| ()));
    v.finish()?;
    if settings.pattern != current.pattern {
        let existing = store::list(uow.tx(), repo, Some(current.kind.as_str()), None, RULES_MAX).await?;
        if existing.iter().any(|r| r.pattern == settings.pattern) {
            return Err(Error::conflict(protection_codes::RULE_EXISTS));
        }
    }
    let push = match &input.push_allow {
        Some(list) => Some(resolve_list(&mut uow, repo_row.owner_id, "push_allow", list).await?),
        None => None,
    };
    let merge = match &input.merge_allow {
        Some(list) => Some(resolve_list(&mut uow, repo_row.owner_id, "merge_allow", list).await?),
        None => None,
    };
    let joined = settings.required_contexts.join("\n");
    let now = uow.now();
    store::update(uow.tx(), rule_id, &settings.fields(current.kind, &joined), now).await?;
    if let Some(entries) = push {
        store_list(&mut uow, rule_id, "push", &entries).await?;
    }
    if let Some(entries) = merge {
        store_list(&mut uow, rule_id, "merge", &entries).await?;
    }
    let rule = read_rule(uow.tx(), repo, rule_id).await?;
    announce(&mut uow, repo_row);
    uow.commit().await?;
    Ok(rule)
}

/// Deletes a rule; what it protected is open to the repository's own permissions from then on.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn delete_protection_rule(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    rule: ProtectionRuleId,
) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let repo_row = granted.into_row();
    if !store::delete(uow.tx(), repo_row.id, rule).await? {
        return Err(Error::NotFound);
    }
    announce(&mut uow, repo_row);
    uow.commit().await?;
    Ok(())
}

/// One rule. Needs read access to the settings (the administrators; an administrator's read token will do).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn get_protection_rule(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    rule: ProtectionRuleId,
) -> Result<ProtectionRule, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Settings))
        .await?;
    let id = granted.row().id;
    let row = store::get(ctx.store().reader(), id, rule)
        .await?
        .ok_or(Error::NotFound)?;
    let allows = store::allows(ctx.store().reader(), id).await?;
    ProtectionRule::from_row(row, &allows)
}

/// The rules of a repository, oldest first. Needs read access to the settings.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_protection_rules(
    ctx: &Ctx,
    actor: &Actor,
    input: ListProtectionRules,
) -> Result<Page<ProtectionRule>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &input.repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Settings))
        .await?;
    let repo = granted.row().id;
    let after: Option<i64> = input
        .page
        .cursor
        .as_ref()
        .map(|c| c.decode(RULES_LIST))
        .transpose()?;
    let limit = input.page.limit();
    let rows = store::list(
        ctx.store().reader(),
        repo,
        input.kind.map(RuleKind::as_str),
        after.map(ProtectionRuleId::new),
        limit + 1,
    )
    .await?;
    let allows = store::allows(ctx.store().reader(), repo).await?;
    let items = rows
        .into_iter()
        .map(|row| ProtectionRule::from_row(row, &allows))
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Page::from_probe(
        items,
        limit,
        |last| Cursor::encode(RULES_LIST, &last.id.get()),
        |item| item,
    ))
}
