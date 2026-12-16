//! Authentication sources (E04.15, E04.12): the administration pages under `/-/admin/auth` (there is no
//! other administration area yet, so these pages start one) and the linked accounts of a user at
//! `/user/settings/linked`. The pages call the services of `cove_core::auth_sources` and hold no rules.
//!
//! - `GET /-/admin/auth`: the sources in order, the local password switch.
//! - `GET /-/admin/auth/new[?kind=ldap|smtp]`, `POST /-/admin/auth`: add an OpenID Connect or OAuth2, LDAP or
//!   SMTP source (the hidden field `kind` of the form says which; absent means OpenID Connect).
//! - `GET /-/admin/auth/{id}`, `POST /-/admin/auth/{id}`: change one (the client secret stays when left empty).
//! - `POST /-/admin/auth/{id}/test|sync|enable|disable|up|down|delete`, `POST /-/admin/auth/local-passwords`.
//! - `GET /user/settings/linked`, `POST /user/settings/linked/{id}/unlink` (linking starts at
//!   `POST /user/oauth2/{id}/link`, see `cove-auth-web`).

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::auth_sources::{
    self, AuthSource, CreateAuthSource, SourceConfig, SourceKind, UpdateAuthSource,
};
use cove_core::instance::{self, UpdateInstanceSettings};
use cove_core::{Ctx, Error};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::shell::Shell;
use crate::{i18n, render};

const MAX_BODY_BYTES: usize = 32 * 1024;
const LDAP_SECURITIES: [&str; 3] = ["starttls", "ldaps", "none"];
const SMTP_SECURITIES: [&str; 3] = ["start_tls", "tls", "none"];
const PROVIDERS: [&str; 8] = [
    "generic",
    "github",
    "gitlab",
    "google",
    "microsoft",
    "keycloak",
    "authentik",
    "oauth2",
];

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/-/admin/auth", get(list_page).post(create))
        .route("/-/admin/auth/new", get(new_page))
        .route("/-/admin/auth/local-passwords", post(local_passwords))
        .route("/-/admin/auth/{id}", get(edit_page).post(update))
        .route("/-/admin/auth/{id}/test", post(test))
        .route("/-/admin/auth/{id}/sync", post(sync))
        .route("/-/admin/auth/{id}/enable", post(enable))
        .route("/-/admin/auth/{id}/disable", post(disable))
        .route("/-/admin/auth/{id}/up", post(move_up))
        .route("/-/admin/auth/{id}/down", post(move_down))
        .route("/-/admin/auth/{id}/delete", post(delete))
        .route("/user/settings/linked", get(linked_page))
        .route("/user/settings/linked/{id}/unlink", post(unlink))
}

#[derive(Deserialize)]
struct Notice {
    saved: Option<String>,
}

fn failure(error: &Error) -> Response {
    match error {
        Error::NotFound | Error::Forbidden | Error::Unauthenticated => StatusCode::NOT_FOUND.into_response(),
        other => {
            tracing::warn!(error = %other, "an authentication source page failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ---- The list -------------------------------------------------------------------------------------------

struct SourceRow {
    id: i64,
    name: String,
    provider: String,
    enabled: bool,
    linked: i64,
    test: Option<(bool, String)>,
    first: bool,
    last: bool,
}

#[derive(Template)]
#[template(path = "pages/admin/auth_sources.html")]
struct ListPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    sources: Vec<SourceRow>,
    local_disabled: bool,
}

/// What the list shows beside the name: the provider of an OpenID source, `ldap host` or `smtp host`.
fn provider_of(source: &AuthSource) -> String {
    let text = |key: &str| source.config.get(key).and_then(Value::as_str).map(str::to_owned);
    match source.kind {
        SourceKind::Oidc => text("provider").unwrap_or_else(|| "generic".to_owned()),
        other => format!("{} {}", other.as_str(), text("host").unwrap_or_default()),
    }
}

async fn list_view(ctx: &Ctx, user: &SignedInUser, saved: bool, error: Option<String>) -> Response {
    let sources = match auth_sources::list_auth_sources(ctx, user.actor()).await {
        Ok(sources) => sources,
        Err(error) => return failure(&error),
    };
    let count = sources.len();
    let rows = sources
        .iter()
        .enumerate()
        .map(|(index, s)| SourceRow {
            id: s.id,
            name: s.name.clone(),
            provider: provider_of(s),
            enabled: s.enabled,
            linked: s.linked_accounts,
            test: s.last_test.as_ref().map(|t| (t.ok, t.message.clone())),
            first: index == 0,
            last: index + 1 == count,
        })
        .collect();
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let mut response = render(&ListPage {
        shell: Shell::new(ctx, user.viewer(), "/-/admin/auth", "admin").await,
        saved,
        general_error: error,
        sources: rows,
        local_disabled: auth_sources::local_passwords_disabled(ctx),
    });
    *response.status_mut() = if response.status() == StatusCode::OK {
        status
    } else {
        response.status()
    };
    response
}

async fn list_page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<Notice>) -> Response {
    list_view(&ctx, &user, q.saved.is_some(), None).await
}

fn message(error: &Error) -> String {
    i18n::error_message(i18n::current(), error)
}

async fn local_passwords(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    #[derive(Deserialize)]
    struct Form {
        #[serde(default)]
        disabled: Option<String>,
    }
    let Ok(form) = serde_urlencoded::from_bytes::<Form>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = instance::update_instance_settings(
        &ctx,
        user.actor(),
        UpdateInstanceSettings {
            local_passwords_disabled: Some(form.disabled.as_deref() == Some("1")),
            ..Default::default()
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to("/-/admin/auth?saved=1").into_response(),
        Err(error @ Error::Conflict { .. }) => list_view(&ctx, &user, false, Some(message(&error))).await,
        Err(error) => failure(&error),
    }
}

async fn simple(ctx: &Ctx, user: &SignedInUser, id: i64, action: &str) -> Response {
    let actor = user.actor();
    let result: Result<(), Error> = match action {
        "test" => auth_sources::test_auth_source(ctx, actor, id).await.map(|_| ()),
        "sync" => auth_sources::sync_auth_source(ctx, actor, id).await.map(|_| ()),
        "enable" => auth_sources::set_auth_source_enabled(ctx, actor, id, true)
            .await
            .map(|_| ()),
        "disable" => auth_sources::set_auth_source_enabled(ctx, actor, id, false)
            .await
            .map(|_| ()),
        "up" | "down" => match auth_sources::list_auth_sources(ctx, actor).await {
            Ok(list) => {
                let mut ids: Vec<i64> = list.iter().map(|s| s.id).collect();
                match ids.iter().position(|i| *i == id) {
                    Some(at) => {
                        let to = if action == "up" {
                            at.saturating_sub(1)
                        } else {
                            (at + 1).min(ids.len() - 1)
                        };
                        ids.swap(at, to);
                        auth_sources::reorder_auth_sources(ctx, actor, ids)
                            .await
                            .map(|_| ())
                    }
                    None => Err(Error::NotFound),
                }
            }
            Err(error) => Err(error),
        },
        _ => Err(Error::NotFound),
    };
    match result {
        Ok(()) if action == "test" || action == "sync" => {
            Redirect::to(&format!("/-/admin/auth/{id}?saved=1")).into_response()
        }
        Ok(()) => Redirect::to("/-/admin/auth?saved=1").into_response(),
        Err(error @ Error::Conflict { .. }) => list_view(ctx, user, false, Some(message(&error))).await,
        Err(error) => failure(&error),
    }
}

async fn test(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    simple(&ctx, &user, id, "test").await
}
async fn sync(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    simple(&ctx, &user, id, "sync").await
}
async fn enable(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    simple(&ctx, &user, id, "enable").await
}
async fn disable(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    simple(&ctx, &user, id, "disable").await
}
async fn move_up(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    simple(&ctx, &user, id, "up").await
}
async fn move_down(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    simple(&ctx, &user, id, "down").await
}

async fn delete(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>, body: Bytes) -> Response {
    #[derive(Deserialize)]
    struct Form {
        #[serde(default)]
        confirm: String,
    }
    let Ok(form) = serde_urlencoded::from_bytes::<Form>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let source = match auth_sources::get_auth_source(&ctx, user.actor(), id).await {
        Ok(source) => source,
        Err(error) => return failure(&error),
    };
    if form.confirm.trim().to_lowercase() != source.name.to_lowercase() {
        let text = i18n::error_text(i18n::current(), cove_core::codes::INCORRECT);
        return list_view(&ctx, &user, false, Some(format!("confirm: {text}"))).await;
    }
    match auth_sources::delete_auth_source(&ctx, user.actor(), id).await {
        Ok(()) => Redirect::to("/-/admin/auth?saved=1").into_response(),
        Err(error @ Error::Conflict { .. }) => list_view(&ctx, &user, false, Some(message(&error))).await,
        Err(error) => failure(&error),
    }
}

// ---- The form -------------------------------------------------------------------------------------------

#[derive(Default, Deserialize)]
struct SourceForm {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    // LDAP and SMTP.
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: String,
    #[serde(default)]
    security: String,
    #[serde(default)]
    skip_verify: Option<String>,
    // LDAP.
    #[serde(default)]
    ca_certificate: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    bind_dn: String,
    #[serde(default)]
    bind_password: String,
    #[serde(default)]
    user_base: String,
    #[serde(default)]
    user_filter: String,
    #[serde(default)]
    user_dn_template: String,
    #[serde(default)]
    admin_filter: String,
    #[serde(default)]
    restricted_filter: String,
    #[serde(default)]
    attr_username: String,
    #[serde(default)]
    attr_full_name: String,
    #[serde(default)]
    attr_email: String,
    #[serde(default)]
    attr_ssh_keys: String,
    #[serde(default)]
    attr_avatar: String,
    #[serde(default)]
    attr_unique_id: String,
    #[serde(default)]
    group_base: String,
    #[serde(default)]
    group_filter: String,
    #[serde(default)]
    group_member_attribute: String,
    #[serde(default)]
    group_user_attribute: String,
    #[serde(default)]
    timeout_secs: String,
    #[serde(default)]
    sync_enabled: Option<String>,
    #[serde(default)]
    sync_interval_secs: String,
    #[serde(default)]
    sync_disable_missing: Option<String>,
    // SMTP.
    #[serde(default)]
    allowed_domains: String,
    // OpenID Connect and OAuth2.
    #[serde(default)]
    provider: String,
    #[serde(default)]
    issuer_url: String,
    #[serde(default)]
    tenant: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    scopes: String,
    #[serde(default)]
    authorization_endpoint: String,
    #[serde(default)]
    token_endpoint: String,
    #[serde(default)]
    userinfo_endpoint: String,
    #[serde(default)]
    claim_groups: String,
    #[serde(default)]
    auto_register: Option<String>,
    #[serde(default)]
    allow_unverified_email: Option<String>,
    #[serde(default)]
    admin_group: String,
    #[serde(default)]
    required_group: String,
    #[serde(default)]
    group_mappings: String,
    #[serde(default)]
    sync_avatar: Option<String>,
    #[serde(default)]
    enabled: Option<String>,
}

fn optional(text: &str) -> Value {
    let text = text.trim();
    if text.is_empty() {
        Value::Null
    } else {
        Value::String(text.to_owned())
    }
}

impl SourceForm {
    /// The kind the form is for (`oidc` when the field is absent).
    fn kind(&self) -> SourceKind {
        SourceKind::parse(self.kind.trim()).unwrap_or(SourceKind::Oidc)
    }

    /// The group mappings of the textarea, one `group=organization/team` per line; the offending line is
    /// the error.
    fn mappings(&self) -> Result<Value, String> {
        let mut mappings = Vec::new();
        for line in self
            .group_mappings
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            let parsed = line
                .split_once('=')
                .and_then(|(group, target)| target.split_once('/').map(|(org, team)| (group, org, team)))
                .filter(|(g, o, t)| !g.trim().is_empty() && !o.trim().is_empty() && !t.trim().is_empty());
            let Some((group, organization, team)) = parsed else {
                return Err(line.to_owned());
            };
            mappings.push(
                json!({"group": group.trim(), "organization": organization.trim(), "team": team.trim()}),
            );
        }
        Ok(Value::Array(mappings))
    }

    fn settings(&self) -> Result<Map<String, Value>, String> {
        match self.kind() {
            SourceKind::Oidc => self.oidc_settings(),
            SourceKind::Ldap => self.ldap_settings(),
            SourceKind::Smtp => Ok(self.smtp_settings()),
        }
    }

    fn smtp_settings(&self) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("host".into(), Value::String(self.host.trim().to_owned()));
        let port = self.port.trim();
        map.insert("port".into(), port.parse::<u16>().map_or(json!(0), |p| json!(p)));
        if !self.security.trim().is_empty() {
            map.insert("security".into(), Value::String(self.security.trim().to_owned()));
        }
        map.insert("skip_verify".into(), Value::Bool(self.skip_verify.is_some()));
        map.insert(
            "allowed_domains".into(),
            Value::Array(
                self.allowed_domains
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|d| !d.is_empty())
                    .map(|d| Value::String(d.to_owned()))
                    .collect(),
            ),
        );
        map.insert("auto_register".into(), Value::Bool(self.auto_register.is_some()));
        map
    }

    fn ldap_settings(&self) -> Result<Map<String, Value>, String> {
        let mut map = Map::new();
        let mut put = |key: &str, value: &str| {
            let value = value.trim();
            if !value.is_empty() {
                map.insert(key.to_owned(), Value::String(value.to_owned()));
            }
        };
        // Members with a default stay out of the map when empty, so the default (or the stored value) applies.
        put("host", &self.host);
        put("security", &self.security);
        put("mode", &self.mode);
        put("attr_username", &self.attr_username);
        put("attr_full_name", &self.attr_full_name);
        put("attr_email", &self.attr_email);
        put("attr_unique_id", &self.attr_unique_id);
        put("group_member_attribute", &self.group_member_attribute);
        put("group_user_attribute", &self.group_user_attribute);
        put("bind_password", &self.bind_password);
        map.insert(
            "port".into(),
            self.port.trim().parse::<u16>().map_or(json!(0), |p| json!(p)),
        );
        for (key, value) in [
            ("timeout_secs", &self.timeout_secs),
            ("sync_interval_secs", &self.sync_interval_secs),
        ] {
            if let Ok(number) = value.trim().parse::<u64>() {
                map.insert(key.to_owned(), json!(number));
            }
        }
        for (key, value) in [
            ("bind_dn", &self.bind_dn),
            ("user_base", &self.user_base),
            ("user_filter", &self.user_filter),
            ("user_dn_template", &self.user_dn_template),
            ("admin_filter", &self.admin_filter),
            ("restricted_filter", &self.restricted_filter),
            ("attr_ssh_keys", &self.attr_ssh_keys),
            ("attr_avatar", &self.attr_avatar),
            ("group_base", &self.group_base),
            ("group_filter", &self.group_filter),
            ("admin_group", &self.admin_group),
            ("required_group", &self.required_group),
        ] {
            map.insert(key.to_owned(), optional(value));
        }
        map.insert("ca_certificate".into(), optional(&self.ca_certificate));
        map.insert("skip_verify".into(), Value::Bool(self.skip_verify.is_some()));
        map.insert("sync_enabled".into(), Value::Bool(self.sync_enabled.is_some()));
        map.insert(
            "sync_disable_missing".into(),
            Value::Bool(self.sync_disable_missing.is_some()),
        );
        map.insert("auto_register".into(), Value::Bool(self.auto_register.is_some()));
        map.insert("group_mappings".into(), self.mappings()?);
        map.insert("sync_avatar".into(), Value::Bool(self.sync_avatar.is_some()));
        Ok(map)
    }

    fn oidc_settings(&self) -> Result<Map<String, Value>, String> {
        let mut map = Map::new();
        map.insert("provider".into(), Value::String(self.provider.trim().to_owned()));
        map.insert("issuer_url".into(), optional(&self.issuer_url));
        map.insert("tenant".into(), optional(&self.tenant));
        map.insert(
            "client_id".into(),
            Value::String(self.client_id.trim().to_owned()),
        );
        map.insert("client_secret".into(), Value::String(self.client_secret.clone()));
        map.insert(
            "scopes".into(),
            Value::Array(
                self.scopes
                    .split_whitespace()
                    .map(|s| Value::String(s.to_owned()))
                    .collect(),
            ),
        );
        map.insert(
            "authorization_endpoint".into(),
            optional(&self.authorization_endpoint),
        );
        map.insert("token_endpoint".into(), optional(&self.token_endpoint));
        map.insert("userinfo_endpoint".into(), optional(&self.userinfo_endpoint));
        map.insert("claim_groups".into(), optional(&self.claim_groups));
        map.insert("auto_register".into(), Value::Bool(self.auto_register.is_some()));
        map.insert(
            "require_verified_email".into(),
            Value::Bool(self.allow_unverified_email.is_none()),
        );
        map.insert("admin_group".into(), optional(&self.admin_group));
        map.insert("required_group".into(), optional(&self.required_group));
        map.insert("group_mappings".into(), self.mappings()?);
        map.insert("sync_avatar".into(), Value::Bool(self.sync_avatar.is_some()));
        Ok(map)
    }

    fn from_source(source: &AuthSource) -> Self {
        let c = &source.config;
        let text = |key: &str| c.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        let flag = |key: &str, default: bool| c.get(key).and_then(Value::as_bool).unwrap_or(default);
        let mappings = c
            .get("group_mappings")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .map(|m| {
                        let f = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
                        format!("{}={}/{}", f("group"), f("organization"), f("team"))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        let on = |b: bool| b.then(|| "1".to_owned());
        let number = |key: &str| {
            c.get(key)
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_default()
        };
        Self {
            kind: source.kind.as_str().to_owned(),
            host: text("host"),
            port: c
                .get("port")
                .and_then(Value::as_u64)
                .filter(|p| *p != 0)
                .map(|p| p.to_string())
                .unwrap_or_default(),
            security: text("security"),
            skip_verify: on(flag("skip_verify", false)),
            ca_certificate: text("ca_certificate"),
            mode: text("mode"),
            bind_dn: text("bind_dn"),
            bind_password: String::new(),
            user_base: text("user_base"),
            user_filter: text("user_filter"),
            user_dn_template: text("user_dn_template"),
            admin_filter: text("admin_filter"),
            restricted_filter: text("restricted_filter"),
            attr_username: text("attr_username"),
            attr_full_name: text("attr_full_name"),
            attr_email: text("attr_email"),
            attr_ssh_keys: text("attr_ssh_keys"),
            attr_avatar: text("attr_avatar"),
            attr_unique_id: text("attr_unique_id"),
            group_base: text("group_base"),
            group_filter: text("group_filter"),
            group_member_attribute: text("group_member_attribute"),
            group_user_attribute: text("group_user_attribute"),
            timeout_secs: number("timeout_secs"),
            sync_enabled: on(flag("sync_enabled", false)),
            sync_interval_secs: number("sync_interval_secs"),
            sync_disable_missing: on(flag("sync_disable_missing", true)),
            allowed_domains: c
                .get("allowed_domains")
                .and_then(Value::as_array)
                .map(|l| l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default(),
            name: source.name.clone(),
            provider: text("provider"),
            issuer_url: text("issuer_url"),
            tenant: text("tenant"),
            client_id: text("client_id"),
            client_secret: String::new(),
            scopes: c
                .get("scopes")
                .and_then(Value::as_array)
                .map(|l| l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                .unwrap_or_default(),
            authorization_endpoint: text("authorization_endpoint"),
            token_endpoint: text("token_endpoint"),
            userinfo_endpoint: text("userinfo_endpoint"),
            claim_groups: text("claim_groups"),
            auto_register: on(flag("auto_register", true)),
            allow_unverified_email: on(!flag("require_verified_email", true)),
            admin_group: text("admin_group"),
            required_group: text("required_group"),
            group_mappings: mappings,
            sync_avatar: on(flag("sync_avatar", false)),
            enabled: on(source.enabled),
        }
    }
}

#[derive(Template)]
#[template(path = "pages/admin/auth_source_form.html")]
struct FormPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    id: Option<i64>,
    form: SourceForm,
    providers: &'static [&'static str],
    securities: &'static [&'static str],
    kind: &'static str,
    secret_set: bool,
    callback_url: String,
    test: Option<(bool, String)>,
    linked: i64,
    sync: Option<(bool, String)>,
    is_ldap: bool,
    is_smtp: bool,
    is_oidc: bool,
}

async fn form_view(
    ctx: &Ctx,
    user: &SignedInUser,
    source: Option<&AuthSource>,
    form: SourceForm,
    saved: bool,
    error: Option<String>,
) -> Response {
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let form_kind = source.map_or_else(|| form.kind(), |s| s.kind);
    let path = source.map_or("/-/admin/auth/new".to_owned(), |s| {
        format!("/-/admin/auth/{}", s.id)
    });
    let mut response = render(&FormPage {
        shell: Shell::new(ctx, user.viewer(), &path, "admin").await,
        saved,
        general_error: error,
        id: source.map(|s| s.id),
        form,
        providers: &PROVIDERS,
        securities: if form_kind == SourceKind::Smtp {
            &SMTP_SECURITIES
        } else {
            &LDAP_SECURITIES
        },
        kind: form_kind.as_str(),
        secret_set: source
            .map(|s| {
                if s.kind == SourceKind::Ldap {
                    "bind_password_set"
                } else {
                    "client_secret_set"
                }
            })
            .and_then(|key| source.and_then(|s| s.config.get(key)))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        callback_url: source.and_then(|s| s.callback_url.clone()).unwrap_or_default(),
        test: source.and_then(|s| s.last_test.as_ref().map(|t| (t.ok, t.message.clone()))),
        linked: source.map_or(0, |s| s.linked_accounts),
        sync: source.and_then(|s| s.last_sync.as_ref().map(|t| (t.ok, t.message.clone()))),
        is_ldap: form_kind == SourceKind::Ldap,
        is_smtp: form_kind == SourceKind::Smtp,
        is_oidc: form_kind == SourceKind::Oidc,
    });
    if response.status() == StatusCode::OK {
        *response.status_mut() = status;
    }
    response
}

#[derive(Deserialize)]
struct NewQuery {
    kind: Option<String>,
}

async fn new_page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<NewQuery>) -> Response {
    // The service decides who may administer: listing is the cheapest way to ask.
    if let Err(error) = auth_sources::list_auth_sources(&ctx, user.actor()).await {
        return failure(&error);
    }
    let kind = q
        .kind
        .as_deref()
        .and_then(SourceKind::parse)
        .unwrap_or(SourceKind::Oidc);
    let form = SourceForm {
        kind: kind.as_str().to_owned(),
        provider: "generic".to_owned(),
        security: match kind {
            SourceKind::Ldap => "starttls".to_owned(),
            SourceKind::Smtp => "start_tls".to_owned(),
            SourceKind::Oidc => String::new(),
        },
        mode: "bind_dn".to_owned(),
        user_filter: "(&(objectClass=inetOrgPerson)(uid=%s))".to_owned(),
        attr_username: "uid".to_owned(),
        attr_full_name: "cn".to_owned(),
        attr_email: "mail".to_owned(),
        attr_unique_id: "entryUUID".to_owned(),
        group_member_attribute: "member".to_owned(),
        group_user_attribute: "dn".to_owned(),
        timeout_secs: "10".to_owned(),
        sync_interval_secs: "3600".to_owned(),
        sync_disable_missing: Some("1".to_owned()),
        auto_register: Some("1".to_owned()),
        enabled: Some("1".to_owned()),
        ..Default::default()
    };
    form_view(&ctx, &user, None, form, false, None).await
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    Query(q): Query<Notice>,
) -> Response {
    match auth_sources::get_auth_source(&ctx, user.actor(), id).await {
        Ok(source) => {
            let form = SourceForm::from_source(&source);
            form_view(&ctx, &user, Some(&source), form, q.saved.is_some(), None).await
        }
        Err(error) => failure(&error),
    }
}

fn form_error(error: &Error) -> String {
    message(error)
}

async fn create(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    // Whoever may not administer gets the same 404 whatever the form holds.
    if let Err(error) = cove_core::system::ensure_administrator(user.actor()) {
        return failure(&error);
    }
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<SourceForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let settings = match form.settings() {
        Ok(settings) => settings,
        Err(line) => {
            let text = i18n::error_text(i18n::current(), cove_core::codes::INVALID);
            return form_view(
                &ctx,
                &user,
                None,
                form,
                false,
                Some(format!("group_mappings: {line}: {text}")),
            )
            .await;
        }
    };
    let created = match SourceConfig::from_settings(form.kind(), settings) {
        Ok(config) => {
            auth_sources::create_auth_source(
                &ctx,
                user.actor(),
                CreateAuthSource {
                    name: form.name.clone(),
                    config,
                    enabled: form.enabled.is_some(),
                },
            )
            .await
        }
        Err(error) => Err(error),
    };
    match created {
        Ok(source) => Redirect::to(&format!("/-/admin/auth/{}?saved=1", source.id)).into_response(),
        Err(error @ (Error::Invalid { .. } | Error::Conflict { .. })) => {
            form_view(&ctx, &user, None, form, false, Some(form_error(&error))).await
        }
        Err(error) => failure(&error),
    }
}

async fn update(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(mut form) = serde_urlencoded::from_bytes::<SourceForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let source = match auth_sources::get_auth_source(&ctx, user.actor(), id).await {
        Ok(source) => source,
        Err(error) => return failure(&error),
    };
    // The kind of a source never changes, whatever the form says.
    form.kind = source.kind.as_str().to_owned();
    let settings = match form.settings() {
        Ok(settings) => settings,
        Err(line) => {
            let text = i18n::error_text(i18n::current(), cove_core::codes::INVALID);
            return form_view(
                &ctx,
                &user,
                Some(&source),
                form,
                false,
                Some(format!("group_mappings: {line}: {text}")),
            )
            .await;
        }
    };
    let result = auth_sources::update_auth_source(
        &ctx,
        user.actor(),
        UpdateAuthSource {
            id,
            name: Some(form.name.clone()),
            enabled: Some(form.enabled.is_some()),
            settings: Some(settings),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("/-/admin/auth/{id}?saved=1")).into_response(),
        Err(error @ (Error::Invalid { .. } | Error::Conflict { .. })) => {
            form_view(&ctx, &user, Some(&source), form, false, Some(form_error(&error))).await
        }
        Err(error) => failure(&error),
    }
}

// ---- Linked accounts ------------------------------------------------------------------------------------

struct LinkedRow {
    id: i64,
    source: String,
    login: String,
    email: String,
    linked_at: i64,
    last: Option<i64>,
}

struct LinkableRow {
    id: i64,
    name: String,
}

#[derive(Template)]
#[template(path = "pages/settings/linked.html")]
struct LinkedPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    linked: Vec<LinkedRow>,
    linkable: Vec<LinkableRow>,
}

async fn linked_view(ctx: &Ctx, user: &SignedInUser, saved: bool, error: Option<String>) -> Response {
    let identities = match auth_sources::list_my_identities(ctx, user.actor()).await {
        Ok(list) => list,
        Err(error) => return failure(&error),
    };
    let sources = auth_sources::list_sign_in_sources(ctx).await.unwrap_or_default();
    let linkable = sources
        .iter()
        .filter(|s| !identities.iter().any(|i| i.source_id == s.id))
        .map(|s| LinkableRow {
            id: s.id,
            name: s.name.clone(),
        })
        .collect();
    let mut response = render(&LinkedPage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings/linked", "settings").await,
        saved,
        general_error: error.clone(),
        section: "linked",
        linked: identities
            .into_iter()
            .map(|i| LinkedRow {
                id: i.id,
                source: i.source_name,
                login: i.login_name,
                email: i.email,
                linked_at: i.created_at.as_unix_millis() / 1000,
                last: i.last_sign_in_at.map(|t| t.as_unix_millis() / 1000),
            })
            .collect(),
        linkable,
    });
    if error.is_some() && response.status() == StatusCode::OK {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

async fn linked_page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<Notice>) -> Response {
    linked_view(&ctx, &user, q.saved.is_some(), None).await
}

async fn unlink(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    match auth_sources::unlink_identity(&ctx, user.actor(), id).await {
        Ok(()) => Redirect::to("/user/settings/linked?saved=1").into_response(),
        Err(error @ Error::Conflict { .. }) => linked_view(&ctx, &user, false, Some(message(&error))).await,
        Err(Error::NotFound) => Redirect::to("/user/settings/linked").into_response(),
        Err(error) => failure(&error),
    }
}
