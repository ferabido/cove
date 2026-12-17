//! Branch and tag protection of a repository (E05.20): `/{owner}/{repo}/settings/branches` lists the rules
//! and creates one, `/{owner}/{repo}/settings/branches/{id}` changes or deletes it. Every field is a field
//! of the service input of the MCP tools (`cove_core::protection`); the pages decide nothing.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::ProtectionRuleId;
use cove_core::protection::{
    self, AllowList, AllowRole, CreateProtectionRule, ListProtectionRules, ProtectionRule, RuleKind,
    UpdateProtectionRule,
};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error};

use super::form::{Fields, ListQuery, MAX_BODY_BYTES, next_link, page_request};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header, unprocessable};
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/settings/branches", get(list).post(create))
        .route(
            "/{owner}/{repo}/settings/branches/{id}",
            get(edit_page).post(edit),
        )
        .route("/{owner}/{repo}/settings/branches/{id}/delete", post(delete))
}

struct Row {
    id: i64,
    kind: String,
    pattern: String,
    summary: Vec<String>,
}

/// The values of the rule form, from a rule, the defaults or a refused post.
#[derive(Clone)]
struct RuleForm {
    kind: &'static str,
    pattern: String,
    restrict_push: bool,
    require_pull_request: bool,
    allow_force_push: bool,
    allow_deletion: bool,
    required_approvals: String,
    dismiss_stale_approvals: bool,
    block_on_changes_requested: bool,
    restrict_merge: bool,
    required_contexts: String,
    require_up_to_date: bool,
    enforce_admins: bool,
    require_code_owner_reviews: bool,
    require_signed_commits: bool,
    push_users: String,
    push_teams: String,
    push_write: bool,
    push_admin: bool,
    merge_users: String,
    merge_teams: String,
    merge_write: bool,
    merge_admin: bool,
}

impl RuleForm {
    fn new(kind: &'static str) -> RuleForm {
        RuleForm {
            kind,
            pattern: String::new(),
            restrict_push: false,
            require_pull_request: false,
            allow_force_push: false,
            allow_deletion: false,
            required_approvals: "0".to_owned(),
            dismiss_stale_approvals: false,
            block_on_changes_requested: true,
            restrict_merge: false,
            required_contexts: String::new(),
            require_up_to_date: false,
            enforce_admins: false,
            require_code_owner_reviews: false,
            require_signed_commits: false,
            push_users: String::new(),
            push_teams: String::new(),
            push_write: false,
            push_admin: false,
            merge_users: String::new(),
            merge_teams: String::new(),
            merge_write: false,
            merge_admin: false,
        }
    }

    fn of(rule: &ProtectionRule) -> RuleForm {
        let join = |names: Vec<&str>| names.join("\n");
        RuleForm {
            kind: kind_value(rule.kind),
            pattern: rule.pattern.clone(),
            restrict_push: rule.restrict_push,
            require_pull_request: rule.require_pull_request,
            allow_force_push: rule.allow_force_push,
            allow_deletion: rule.allow_deletion,
            required_approvals: rule.required_approvals.to_string(),
            dismiss_stale_approvals: rule.dismiss_stale_approvals,
            block_on_changes_requested: rule.block_on_changes_requested,
            restrict_merge: rule.restrict_merge,
            required_contexts: rule.required_contexts.join("\n"),
            require_up_to_date: rule.require_up_to_date,
            enforce_admins: rule.enforce_admins,
            require_code_owner_reviews: rule.require_code_owner_reviews,
            require_signed_commits: rule.require_signed_commits,
            push_users: join(rule.push_allow.users.iter().map(|u| u.name.as_str()).collect()),
            push_teams: join(rule.push_allow.teams.iter().map(|t| t.name.as_str()).collect()),
            push_write: rule.push_allow.roles.contains(&AllowRole::Write),
            push_admin: rule.push_allow.roles.contains(&AllowRole::Admin),
            merge_users: join(rule.merge_allow.users.iter().map(|u| u.name.as_str()).collect()),
            merge_teams: join(rule.merge_allow.teams.iter().map(|t| t.name.as_str()).collect()),
            merge_write: rule.merge_allow.roles.contains(&AllowRole::Write),
            merge_admin: rule.merge_allow.roles.contains(&AllowRole::Admin),
        }
    }

    fn read(fields: &Fields) -> RuleForm {
        RuleForm {
            kind: if fields.get("kind") == "tag" {
                "tag"
            } else {
                "branch"
            },
            pattern: fields.get("pattern").to_owned(),
            restrict_push: fields.on("restrict_push"),
            require_pull_request: fields.on("require_pull_request"),
            allow_force_push: fields.on("allow_force_push"),
            allow_deletion: fields.on("allow_deletion"),
            required_approvals: fields.get("required_approvals").to_owned(),
            dismiss_stale_approvals: fields.on("dismiss_stale_approvals"),
            block_on_changes_requested: fields.on("block_on_changes_requested"),
            restrict_merge: fields.on("restrict_merge"),
            required_contexts: fields.raw("required_contexts").to_owned(),
            require_up_to_date: fields.on("require_up_to_date"),
            enforce_admins: fields.on("enforce_admins"),
            require_code_owner_reviews: fields.on("require_code_owner_reviews"),
            require_signed_commits: fields.get("kind") != "tag" && fields.on("require_signed_commits"),
            push_users: fields.raw("push_users").to_owned(),
            push_teams: fields.raw("push_teams").to_owned(),
            push_write: fields.on("push_write"),
            push_admin: fields.on("push_admin"),
            merge_users: fields.raw("merge_users").to_owned(),
            merge_teams: fields.raw("merge_teams").to_owned(),
            merge_write: fields.on("merge_write"),
            merge_admin: fields.on("merge_admin"),
        }
    }

    /// The number of approvals, or the error of the field.
    fn approvals(&self) -> Result<u32, Error> {
        match self.required_approvals.trim() {
            "" => Ok(0),
            text => text
                .parse()
                .map_err(|_| Error::invalid("required_approvals", cove_core::codes::INVALID)),
        }
    }

    fn list(users: &str, teams: &str, write: bool, admin: bool) -> AllowList {
        let lines = |text: &str| {
            text.split(['\n', ','])
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let mut roles = Vec::new();
        if write {
            roles.push(AllowRole::Write);
        }
        if admin {
            roles.push(AllowRole::Admin);
        }
        AllowList {
            users: lines(users),
            teams: lines(teams),
            roles,
        }
    }

    fn contexts(&self) -> Vec<String> {
        self.required_contexts
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }

    fn push_allow(&self) -> AllowList {
        Self::list(
            &self.push_users,
            &self.push_teams,
            self.push_write,
            self.push_admin,
        )
    }

    fn merge_allow(&self) -> AllowList {
        Self::list(
            &self.merge_users,
            &self.merge_teams,
            self.merge_write,
            self.merge_admin,
        )
    }
}

fn kind_value(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::Branch => "branch",
        RuleKind::Tag => "tag",
    }
}

fn summary(rule: &ProtectionRule) -> Vec<String> {
    let mut parts = Vec::new();
    let mut add = |on: bool, key: &str| {
        if on {
            parts.push(i18n::t(key).into_owned());
        }
    };
    add(rule.restrict_push, "prot.s_restrict_push");
    add(rule.require_pull_request, "prot.s_require_pull_request");
    add(rule.allow_force_push, "prot.s_allow_force_push");
    add(rule.allow_deletion, "prot.s_allow_deletion");
    add(rule.restrict_merge, "prot.s_restrict_merge");
    add(rule.require_up_to_date, "prot.s_require_up_to_date");
    add(rule.require_code_owner_reviews, "prot.s_code_owners");
    add(rule.enforce_admins, "prot.s_enforce_admins");
    add(rule.require_signed_commits, "prot.s_require_signed_commits");
    if rule.required_approvals > 0 {
        parts.push(i18n::tf(
            "prot.s_approvals",
            "n",
            &rule.required_approvals.to_string(),
        ));
    }
    if !rule.required_contexts.is_empty() {
        parts.push(i18n::tf(
            "prot.s_contexts",
            "n",
            &rule.required_contexts.len().to_string(),
        ));
    }
    parts
}

fn row(rule: &ProtectionRule) -> Row {
    Row {
        id: rule.id.get(),
        kind: i18n::t(match rule.kind {
            RuleKind::Branch => "prot.kind_branch",
            RuleKind::Tag => "prot.kind_tag",
        })
        .into_owned(),
        pattern: rule.pattern.clone(),
        summary: summary(rule),
    }
}

#[derive(Template)]
#[template(path = "pages/repo_settings/protection.html")]
struct ListPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    rows: Vec<Row>,
    next_url: Option<String>,
    form: RuleForm,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/protection_edit.html")]
struct EditPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    id: i64,
    form: RuleForm,
}

async fn list_page(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name): (&str, &str),
    saved: bool,
    cursor: &str,
    errors: FormErrors,
    form: RuleForm,
) -> Response {
    let path = format!("/{owner}/{name}/settings/branches");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let list = match protection::list_protection_rules(
        ctx,
        user.actor(),
        ListProtectionRules {
            repo: header.repo_ref(),
            kind: None,
            page: page_request(cursor),
        },
    )
    .await
    {
        Ok(list) => list,
        Err(error) => return failure(&error, &path),
    };
    let refused = errors.any();
    unprocessable(
        render(&ListPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "branches",
            saved,
            errors,
            rows: list.items.iter().map(row).collect(),
            next_url: next_link(&path, list.next_cursor),
            form,
        }),
        refused,
    )
}

async fn list(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Response {
    list_page(
        &ctx,
        &user,
        (&owner, &name),
        !query.saved.is_empty(),
        &query.cursor,
        FormErrors::default(),
        RuleForm::new("branch"),
    )
    .await
}

fn parse(body: &Bytes) -> Option<Fields> {
    (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(body))
        .flatten()
}

fn is_access_error(error: &Error) -> bool {
    matches!(error, Error::NotFound | Error::Forbidden | Error::Unauthenticated)
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let form = RuleForm::read(&fields);
    let result = async {
        let kind = if form.kind == "tag" {
            RuleKind::Tag
        } else {
            RuleKind::Branch
        };
        let mut input = CreateProtectionRule::new(RepoRef::name(&owner, &name), kind, form.pattern.clone());
        input.restrict_push = form.restrict_push;
        input.require_pull_request = form.require_pull_request;
        input.allow_force_push = form.allow_force_push;
        input.allow_deletion = form.allow_deletion;
        input.required_approvals = form.approvals()?;
        input.dismiss_stale_approvals = form.dismiss_stale_approvals;
        input.block_on_changes_requested = form.block_on_changes_requested;
        input.restrict_merge = form.restrict_merge;
        input.required_contexts = form.contexts();
        input.require_up_to_date = form.require_up_to_date;
        input.enforce_admins = form.enforce_admins;
        input.require_code_owner_reviews = form.require_code_owner_reviews;
        input.require_signed_commits = form.require_signed_commits;
        input.push_allow = form.push_allow();
        input.merge_allow = form.merge_allow();
        protection::create_protection_rule(&ctx, user.actor(), input).await
    }
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/branches?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => {
            failure(&error, &format!("/{owner}/{name}/settings/branches"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "pattern");
            list_page(&ctx, &user, (&owner, &name), false, "", errors, form).await
        }
    }
}

async fn edit_view(
    ctx: &Ctx,
    user: &SignedInUser,
    (owner, name, id): (&str, &str, i64),
    saved: bool,
    errors: FormErrors,
    form: Option<RuleForm>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/branches/{id}");
    let header = match settings_header(ctx, user.viewer(), owner, name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let form = match form {
        Some(form) => form,
        None => {
            match protection::get_protection_rule(
                ctx,
                user.actor(),
                header.repo_ref(),
                ProtectionRuleId::new(id),
            )
            .await
            {
                Ok(rule) => RuleForm::of(&rule),
                Err(error) => return failure(&error, &path),
            }
        }
    };
    let refused = errors.any();
    unprocessable(
        render(&EditPage {
            shell: Shell::new(ctx, user.viewer(), &path, "dashboard").await,
            repo: header,
            section: "branches",
            saved,
            errors,
            id,
            form,
        }),
        refused,
    )
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
    Query(query): Query<ListQuery>,
) -> Response {
    edit_view(
        &ctx,
        &user,
        (&owner, &name, id),
        !query.saved.is_empty(),
        FormErrors::default(),
        None,
    )
    .await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut form = RuleForm::read(&fields);
    let result = async {
        let input = UpdateProtectionRule {
            repo: Some(RepoRef::name(&owner, &name)),
            rule: Some(ProtectionRuleId::new(id)),
            pattern: Some(form.pattern.clone()),
            restrict_push: Some(form.restrict_push),
            require_pull_request: Some(form.require_pull_request),
            allow_force_push: Some(form.allow_force_push),
            allow_deletion: Some(form.allow_deletion),
            required_approvals: Some(form.approvals()?),
            dismiss_stale_approvals: Some(form.dismiss_stale_approvals),
            block_on_changes_requested: Some(form.block_on_changes_requested),
            restrict_merge: Some(form.restrict_merge),
            required_contexts: Some(form.contexts()),
            require_up_to_date: Some(form.require_up_to_date),
            enforce_admins: Some(form.enforce_admins),
            require_code_owner_reviews: Some(form.require_code_owner_reviews),
            require_signed_commits: Some(form.require_signed_commits),
            push_allow: Some(form.push_allow()),
            merge_allow: Some(form.merge_allow()),
        };
        protection::update_protection_rule(&ctx, user.actor(), input).await
    }
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("/{owner}/{name}/settings/branches/{id}?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => {
            failure(&error, &format!("/{owner}/{name}/settings/branches"))
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "pattern");
            // The kind is not part of the form of an existing rule: keep what the rule has.
            form.kind = if fields.get("kind") == "tag" {
                "tag"
            } else {
                "branch"
            };
            edit_view(&ctx, &user, (&owner, &name, id), false, errors, Some(form)).await
        }
    }
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    match protection::delete_protection_rule(
        &ctx,
        user.actor(),
        RepoRef::name(&owner, &name),
        ProtectionRuleId::new(id),
    )
    .await
    {
        Ok(()) => Redirect::to(&format!("/{owner}/{name}/settings/branches?saved=1")).into_response(),
        Err(error) => failure(&error, &format!("/{owner}/{name}/settings/branches")),
    }
}
