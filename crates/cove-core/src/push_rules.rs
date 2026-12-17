//! Custom server-side hooks (E06.13): declarative push rules, defined by administrators.
//!
//! # What is feasible, and the limit
//!
//! Gitea lets administrators put shell scripts into a repository's `hooks/` directory. This server never
//! starts a program (`scripts/check-no-processes.sh`), so there is **no script hook**, and no setting that
//! would turn it on. What administrators get instead are *rules*: data evaluated in-process inside the
//! `pre_receive` callback ([`git_receive`](crate::git_receive)), after the built-in checks (write access,
//! limits, branch and tag protection).
//!
//! A rule names a reference glob (against the full name, `refs/heads/release/*`; `*` any text, `?` one
//! character), the actions it covers (`create`, `update`, `force_update`, `delete`) and optionally a *push
//! option*. Without a push option the rule refuses every matching change; with one the change passes when
//! the client sent that option (`git push -o <option>`), which gives a deliberate-action gate such as
//! "tags may only be deleted with `-o confirm-delete`". A rule belongs to one repository or, without
//! one, to all. Rules apply to everybody, administrators included.
//!
//! Not possible without running code: inspecting commit contents (messages, paths, file bodies), calling
//! other systems, and arbitrary logic. Those belong to a CI job (`actions`) or a webhook.
//!
//! | Function | Who may |
//! |---|---|
//! | [`create_push_rule`], [`list_push_rules`], [`get_push_rule`], [`set_push_rule_active`], [`delete_push_rule`] | administrators; a token needs `write:admin` (`read:admin` to read) |

use cove_store::Timestamp;
use cove_store::ids::RepoId;
use cove_store::push_rules::{self as store, NewPushRule, PushRuleRow};
use serde::Serialize;

use crate::actor::{Access, Actor};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::hooks::branch_matches;
use crate::instance::administer;
use crate::page::{Cursor, Page, PageRequest};
use crate::protection::PushAction;
use crate::repos::{self, RepoRef};

/// The most rules.
pub const RULES_MAX: i64 = 500;
/// The longest glob, name, option and message.
pub const TEXT_MAX_LEN: usize = 255;

const LIST: &str = "push_rules";

/// What a rule covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    /// A reference is created.
    Create,
    /// A reference moves forward.
    Update,
    /// A reference moves to a commit that does not contain the old one.
    ForceUpdate,
    /// A reference is deleted.
    Delete,
}

impl RuleAction {
    /// Every action.
    pub const ALL: [RuleAction; 4] = [Self::Create, Self::Update, Self::ForceUpdate, Self::Delete];

    /// The stable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Update => "update",
            Self::ForceUpdate => "force_update",
            Self::Delete => "delete",
        }
    }

    /// The action of a name.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == text.trim())
    }

    fn of(action: PushAction) -> Self {
        match action {
            PushAction::Create => Self::Create,
            PushAction::Update => Self::Update,
            PushAction::ForceUpdate => Self::ForceUpdate,
            PushAction::Delete => Self::Delete,
        }
    }
}

/// A rule as an administrator sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PushRule {
    /// The id.
    pub id: i64,
    /// The repository; `None`: every repository.
    pub repository: Option<RepoId>,
    /// A name for people (user content).
    pub name: String,
    /// The reference glob.
    pub ref_glob: String,
    /// The actions it covers.
    pub actions: Vec<RuleAction>,
    /// The push option that lets a change pass; empty: the change is always refused.
    pub require_push_option: String,
    /// The sentence for the client (user content); may be empty.
    pub message: String,
    /// Switched on.
    pub active: bool,
    /// When it was made.
    pub created_at: Timestamp,
}

impl PushRule {
    fn from_row(row: PushRuleRow) -> Self {
        Self {
            id: row.id,
            repository: row.repository_id,
            name: row.name,
            ref_glob: row.ref_glob,
            actions: row.actions.split(',').filter_map(RuleAction::parse).collect(),
            require_push_option: row.require_push_option,
            message: row.message,
            active: row.active,
            created_at: row.created_at,
        }
    }
}

/// Input of [`create_push_rule`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatePushRule {
    /// The repository; `None`: every repository.
    pub repository: Option<RepoRef>,
    /// A name for people.
    pub name: Option<String>,
    /// The reference glob (`refs/heads/release/*`).
    pub ref_glob: String,
    /// The actions; every action when empty.
    pub actions: Vec<RuleAction>,
    /// The push option that lets a change pass.
    pub require_push_option: Option<String>,
    /// The sentence for the client.
    pub message: Option<String>,
}

fn check_text(text: &str, required: bool) -> Result<(), &'static str> {
    if required && text.is_empty() {
        Err(codes::REQUIRED)
    } else if text.chars().count() > TEXT_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if text.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// Makes a rule.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (the repository); `Invalid` on `ref_glob`
/// (`required`, `too_long`, `invalid`), `name`, `require_push_option` and `message`; `Conflict` with
/// [`codes::LIMIT_REACHED`] ([`RULES_MAX`] rules).
pub async fn create_push_rule(ctx: &Ctx, actor: &Actor, input: CreatePushRule) -> Result<PushRule, Error> {
    administer(actor, Access::Write)?;
    let glob = input.ref_glob.trim();
    let name = input.name.as_deref().map(str::trim).unwrap_or("");
    let option = input.require_push_option.as_deref().map(str::trim).unwrap_or("");
    let message = input.message.as_deref().map(str::trim).unwrap_or("");
    let mut v = Validation::new();
    v.check("ref_glob", check_text(glob, true));
    v.check("name", check_text(name, false));
    v.check("require_push_option", check_text(option, false));
    v.check("message", check_text(message, false));
    if option.contains(char::is_whitespace) || option.contains('=') {
        v.check("require_push_option", Err(codes::INVALID));
    }
    v.finish()?;
    let repository = match input.repository {
        Some(repo) => Some(repos::repository_for_git(ctx, actor, repo, false).await?.id),
        None => None,
    };
    let actions: Vec<RuleAction> = if input.actions.is_empty() {
        RuleAction::ALL.to_vec()
    } else {
        RuleAction::ALL
            .into_iter()
            .filter(|a| input.actions.contains(a))
            .collect()
    };
    let actions_text = actions.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(",");
    let mut uow = ctx.write(actor).await?;
    if store::count(uow.tx()).await? >= RULES_MAX {
        return Err(Error::conflict(codes::LIMIT_REACHED));
    }
    let now = uow.now();
    let id = store::insert(
        uow.tx(),
        &NewPushRule {
            repository,
            name,
            ref_glob: glob,
            actions: &actions_text,
            require_push_option: option,
            message,
            active: true,
            created_by: actor.user_id(),
            now,
        },
    )
    .await?;
    let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(PushRule::from_row(row))
}

/// The rules, oldest first. `repository` limits the list to one repository's rules; without it all rules
/// are listed.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_push_rules(
    ctx: &Ctx,
    actor: &Actor,
    repository: Option<RepoRef>,
    page: PageRequest,
) -> Result<Page<PushRule>, Error> {
    administer(actor, Access::Read)?;
    let scope = match repository {
        Some(repo) => Some(Some(repos::repository_for_git(ctx, actor, repo, false).await?.id)),
        None => None,
    };
    let after: Option<i64> = page.cursor.as_ref().map(|c| c.decode(LIST)).transpose()?;
    let limit = page.limit();
    let rows = store::list(ctx.store().reader(), scope, after, limit + 1).await?;
    let items = rows.into_iter().map(PushRule::from_row).collect::<Vec<_>>();
    Ok(Page::from_probe(
        items,
        limit,
        |last| Cursor::encode(LIST, &last.id),
        |item| item,
    ))
}

/// One rule.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn get_push_rule(ctx: &Ctx, actor: &Actor, id: i64) -> Result<PushRule, Error> {
    administer(actor, Access::Read)?;
    store::get(ctx.store().reader(), id)
        .await?
        .map(PushRule::from_row)
        .ok_or(Error::NotFound)
}

/// Switches a rule on or off.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn set_push_rule_active(
    ctx: &Ctx,
    actor: &Actor,
    id: i64,
    active: bool,
) -> Result<PushRule, Error> {
    administer(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    if !store::set_active(uow.tx(), id, active).await? {
        return Err(Error::NotFound);
    }
    let row = store::get(uow.tx(), id).await?.ok_or(Error::Internal)?;
    uow.commit().await?;
    Ok(PushRule::from_row(row))
}

/// Deletes a rule.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn delete_push_rule(ctx: &Ctx, actor: &Actor, id: i64) -> Result<(), Error> {
    administer(actor, Access::Write)?;
    let mut uow = ctx.write(actor).await?;
    if !store::delete(uow.tx(), id).await? {
        return Err(Error::NotFound);
    }
    uow.commit().await?;
    Ok(())
}

/// What the receive hook asks: the sentence that refuses one reference change, or `None` when no rule
/// does. Called for every updated reference of a push, after the built-in checks.
pub(crate) async fn refusal_of(
    ctx: &Ctx,
    repository: RepoId,
    reference: &str,
    action: PushAction,
    push_options: &[String],
) -> Result<Option<String>, Error> {
    let rules = store::active_for(ctx.store().reader(), repository).await?;
    Ok(first_refusal(
        &rules,
        reference,
        RuleAction::of(action),
        push_options,
    ))
}

fn first_refusal(
    rules: &[PushRuleRow],
    reference: &str,
    action: RuleAction,
    push_options: &[String],
) -> Option<String> {
    for rule in rules {
        if !rule.actions.split(',').any(|a| a == action.as_str())
            || !branch_matches(&rule.ref_glob, reference)
        {
            continue;
        }
        let option = rule.require_push_option.as_str();
        if !option.is_empty() && push_options.iter().any(|o| o.trim() == option) {
            continue;
        }
        let what = action.as_str().replace('_', " ");
        let mut text = format!("{reference}: {what} refused by push rule {}", rule.id);
        if !rule.name.is_empty() {
            text.push_str(&format!(" ({})", rule.name));
        }
        if !rule.message.is_empty() {
            text.push_str(&format!(": {}", rule.message));
        }
        if !option.is_empty() {
            text.push_str(&format!(" (allowed with `git push -o {option}`)"));
        }
        return Some(text);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(glob: &str, actions: &str, option: &str) -> PushRuleRow {
        PushRuleRow {
            id: 1,
            repository_id: None,
            name: String::new(),
            ref_glob: glob.to_owned(),
            actions: actions.to_owned(),
            require_push_option: option.to_owned(),
            message: "no".to_owned(),
            active: true,
            created_by: None,
            created_at: Timestamp::from_unix_millis(0),
        }
    }

    #[test]
    fn rules_match_by_glob_action_and_push_option() {
        let rules = [
            rule("refs/tags/*", "delete", "confirm"),
            rule("refs/heads/frozen", "create,update,force_update,delete", ""),
        ];
        let none: Vec<String> = Vec::new();
        assert!(
            first_refusal(&rules, "refs/tags/v1", RuleAction::Delete, &none)
                .unwrap()
                .contains("-o confirm")
        );
        assert!(
            first_refusal(
                &rules,
                "refs/tags/v1",
                RuleAction::Delete,
                &["confirm".to_owned()]
            )
            .is_none()
        );
        assert!(first_refusal(&rules, "refs/tags/v1", RuleAction::Create, &none).is_none());
        assert!(
            first_refusal(
                &rules,
                "refs/heads/frozen",
                RuleAction::Update,
                &["confirm".to_owned()]
            )
            .unwrap()
            .ends_with("no")
        );
        assert!(first_refusal(&rules, "refs/heads/main", RuleAction::Update, &none).is_none());
    }
}
