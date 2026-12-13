//! The security settings `/user/settings/security` (E04.8, E04.9): the authenticator app with its QR code,
//! recovery codes, passkeys and security keys. All on `cove_core::twofa`.
//!
//! | Path | |
//! |---|---|
//! | `/user/settings/security` | the page |
//! | `/user/settings/security/totp` | `GET` the enrolment (QR code, key, confirming code); `POST …/begin`, `…/confirm`, `…/disable` |
//! | `/user/settings/security/recovery` | `POST` new recovery codes (shown once) |
//! | `/user/settings/security/credentials/options`, `/user/settings/security/credentials` | `POST` JSON: the WebAuthn registration ceremony the module script `js/webauthn.js` runs |
//! | `/user/settings/security/credentials/{id}/rename`, `…/delete` | `POST` |
//!
//! While the instance requires two-factor authentication this is the one place users without a second
//! factor can reach (`cove-auth-web`'s session layer).

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SessionCookieUpdate, SignedInUser};
use cove_core::sessions;
use cove_core::twofa::{self, CredentialKind, DisableTotp};
use cove_core::users::{Password, UserRef};
use cove_core::{Ctx, Error};
use serde::Deserialize;
use serde_json::json;

use super::shell::Shell;
use crate::i18n;
use crate::render;

const MAX_BODY_BYTES: usize = 64 * 1024;
const PAGE: &str = "/user/settings/security";

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route(PAGE, get(security_page))
        .route("/user/settings/security/totp", get(totp_page))
        .route("/user/settings/security/totp/begin", post(totp_begin))
        .route("/user/settings/security/totp/confirm", post(totp_confirm))
        .route("/user/settings/security/totp/disable", post(totp_disable))
        .route("/user/settings/security/recovery", post(recovery_new))
        .route(
            "/user/settings/security/credentials/options",
            post(credential_options),
        )
        .route("/user/settings/security/credentials", post(credential_finish))
        .route(
            "/user/settings/security/credentials/{id}/rename",
            post(credential_rename),
        )
        .route(
            "/user/settings/security/credentials/{id}/delete",
            post(credential_delete),
        )
}

fn text_for(code: &'static str) -> Option<String> {
    Some(i18n::error_text(i18n::current(), code))
}

fn unprocessable(mut response: Response) -> Response {
    *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    response
}

fn internal(error: &Error, what: &str) -> Response {
    tracing::warn!(%error, "{what}");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn rate_limited(retry_after: std::time::Duration) -> Response {
    let mut response = StatusCode::TOO_MANY_REQUESTS.into_response();
    if let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

// ---------------------------------------------------------------------------------------------------
// The page

struct CredentialView {
    id: i64,
    name: String,
    kind_label: String,
    created: String,
    last_used: String,
}

#[derive(Default)]
struct SecurityErrors {
    disable_password: Option<String>,
    disable_code: Option<String>,
    recovery_password: Option<String>,
    /// The credential the failed removal was about, and why.
    delete: Option<(i64, String)>,
    rename: Option<(i64, String)>,
}

#[derive(Template)]
#[template(path = "pages/settings/security.html")]
struct SecurityPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    required_notice: bool,
    enabled: bool,
    policy_required: bool,
    totp_enabled: bool,
    recovery_left: String,
    has_recovery: bool,
    credentials: Vec<CredentialView>,
    errors: SecurityErrors,
}

#[derive(Default, Deserialize)]
struct PageQuery {
    #[serde(default)]
    saved: Option<String>,
    #[serde(default)]
    required: Option<String>,
}

async fn security_view(
    ctx: &Ctx,
    user: &SignedInUser,
    query: &PageQuery,
    errors: SecurityErrors,
) -> Response {
    let status = match twofa::status(ctx, user.actor()).await {
        Ok(status) => status,
        Err(error) => return internal(&error, "the security settings could not be read"),
    };
    let failed = errors.disable_password.is_some()
        || errors.disable_code.is_some()
        || errors.recovery_password.is_some()
        || errors.delete.is_some()
        || errors.rename.is_some();
    let locale = i18n::current();
    let credentials = status
        .credentials
        .iter()
        .map(|c| CredentialView {
            id: c.id,
            name: c.name.clone(),
            kind_label: match c.kind {
                CredentialKind::Passkey => locale.t("security.kind_passkey").into_owned(),
                CredentialKind::SecurityKey => locale.t("security.kind_security_key").into_owned(),
            },
            created: i18n::date(c.created_at.as_unix_millis() / 1000),
            last_used: c.last_used_at.map_or_else(
                || locale.t("security.credential_never").into_owned(),
                |at| i18n::ago(at.as_unix_millis() / 1000),
            ),
        })
        .collect();
    let response = render(&SecurityPage {
        shell: Shell::new(ctx, user.viewer(), PAGE, "settings").await,
        saved: query.saved.is_some(),
        general_error: None,
        section: "security",
        required_notice: query.required.is_some() && !status.enabled,
        enabled: status.enabled,
        policy_required: status.required,
        totp_enabled: status.totp_enabled,
        recovery_left: locale.tn("security.recovery_left", i64::from(status.recovery_codes_left)),
        has_recovery: status.enabled,
        credentials,
        errors,
    });
    if failed { unprocessable(response) } else { response }
}

async fn security_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Query(query): Query<PageQuery>,
) -> Response {
    security_view(&ctx, &user, &query, SecurityErrors::default()).await
}

// ---------------------------------------------------------------------------------------------------
// The authenticator app

#[derive(Template)]
#[template(path = "pages/settings/security_totp.html")]
struct TotpPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    qr: String,
    secret: String,
    code_error: Option<String>,
}

/// The QR code of `uri` as an inline SVG, without the XML prolog.
fn qr_svg(uri: &str) -> String {
    use qrcode::render::svg;
    let Ok(code) = qrcode::QrCode::new(uri.as_bytes()) else {
        return String::new();
    };
    let image = code
        .render::<svg::Color>()
        .min_dimensions(224, 224)
        .quiet_zone(true)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build();
    match image.find("<svg") {
        Some(start) => image[start..].to_owned(),
        None => String::new(),
    }
}

async fn totp_view(ctx: &Ctx, user: &SignedInUser, code_error: Option<String>) -> Response {
    let enrolment = match twofa::pending_totp(ctx, user.actor()).await {
        Ok(Some(enrolment)) => enrolment,
        Ok(None) => return Redirect::to(PAGE).into_response(),
        Err(error) => return internal(&error, "the enrolment could not be read"),
    };
    let failed = code_error.is_some();
    let response = render(&TotpPage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings/security/totp", "settings").await,
        saved: false,
        general_error: None,
        section: "security",
        qr: qr_svg(&enrolment.uri),
        secret: enrolment.secret.clone(),
        code_error,
    });
    if failed { unprocessable(response) } else { response }
}

async fn totp_page(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    totp_view(&ctx, &user, None).await
}

async fn totp_begin(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    match twofa::begin_totp(&ctx, user.actor()).await {
        Ok(_) => Redirect::to("/user/settings/security/totp").into_response(),
        Err(Error::Conflict { .. }) => Redirect::to(PAGE).into_response(),
        Err(error) => internal(&error, "the enrolment could not be started"),
    }
}

#[derive(Default, Deserialize)]
struct CodeForm {
    #[serde(default)]
    code: String,
}

#[derive(Template)]
#[template(path = "pages/settings/security_codes.html")]
struct CodesPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    codes: Vec<String>,
}

async fn codes_view(ctx: &Ctx, user: &SignedInUser, codes: Vec<String>) -> Response {
    let mut response = render(&CodesPage {
        shell: Shell::new(ctx, user.viewer(), PAGE, "settings").await,
        saved: false,
        general_error: None,
        section: "security",
        codes,
    });
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// After the second factors of the user changed: the other sessions end and this one gets a new value
/// (E04.10), so a value stolen before the change is worthless.
async fn rotated(ctx: &Ctx, user: &SignedInUser, mut response: Response) -> Response {
    match sessions::rotate_sessions_of(ctx, user.actor(), UserRef::Id(user.id()), Some(user.session().id))
        .await
    {
        Ok(done) => {
            if let Some(secret) = done.secret {
                response
                    .extensions_mut()
                    .insert(SessionCookieUpdate::NewValue(secret));
            }
        }
        Err(error) => tracing::warn!(%error, "the sessions could not be rotated"),
    }
    response
}

async fn totp_confirm(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<CodeForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match twofa::confirm_totp(&ctx, user.actor(), &form.code).await {
        Ok(codes) => {
            let response = codes_view(&ctx, &user, codes.expose().to_vec()).await;
            rotated(&ctx, &user, response).await
        }
        Err(Error::Invalid { .. }) => totp_view(&ctx, &user, text_for(cove_core::codes::INCORRECT)).await,
        Err(Error::RateLimited { retry_after }) => rate_limited(retry_after),
        Err(Error::NotFound | Error::Conflict { .. }) => Redirect::to(PAGE).into_response(),
        Err(error) => internal(&error, "the enrolment could not be confirmed"),
    }
}

#[derive(Default, Deserialize)]
struct DisableForm {
    #[serde(default)]
    password: String,
    #[serde(default)]
    code: String,
}

async fn totp_disable(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<DisableForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let input = DisableTotp {
        password: Password::new(form.password),
        code: form.code,
    };
    let query = PageQuery::default();
    match twofa::disable_totp(&ctx, user.actor(), input).await {
        Ok(()) => {
            rotated(
                &ctx,
                &user,
                Redirect::to("/user/settings/security?saved=1").into_response(),
            )
            .await
        }
        Err(Error::Invalid { fields }) => {
            let mut errors = SecurityErrors::default();
            for field in fields {
                match field.field.as_ref() {
                    "password" => errors.disable_password = text_for(field.code),
                    "code" => errors.disable_code = text_for(field.code),
                    _ => {}
                }
            }
            security_view(&ctx, &user, &query, errors).await
        }
        Err(Error::RateLimited { retry_after }) => rate_limited(retry_after),
        Err(Error::NotFound) => Redirect::to(PAGE).into_response(),
        Err(error) => internal(&error, "the authenticator app could not be turned off"),
    }
}

#[derive(Default, Deserialize)]
struct PasswordForm {
    #[serde(default)]
    password: String,
}

async fn recovery_new(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<PasswordForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match twofa::regenerate_recovery_codes(&ctx, user.actor(), &Password::new(form.password)).await {
        Ok(codes) => {
            let response = codes_view(&ctx, &user, codes.expose().to_vec()).await;
            rotated(&ctx, &user, response).await
        }
        Err(Error::Invalid { .. }) => {
            let errors = SecurityErrors {
                recovery_password: text_for(cove_core::codes::INCORRECT),
                ..Default::default()
            };
            security_view(&ctx, &user, &PageQuery::default(), errors).await
        }
        Err(Error::RateLimited { retry_after }) => rate_limited(retry_after),
        Err(Error::NotFound) => Redirect::to(PAGE).into_response(),
        Err(error) => internal(&error, "new recovery codes could not be made"),
    }
}

// ---------------------------------------------------------------------------------------------------
// Passkeys and security keys

fn json_response(status: StatusCode, value: serde_json::Value) -> Response {
    let mut response = (status, value.to_string()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn json_error(error: &Error) -> Response {
    match error {
        Error::Invalid { .. } => json_response(StatusCode::UNPROCESSABLE_ENTITY, json!({"error": "invalid"})),
        Error::Conflict { .. } => json_response(StatusCode::CONFLICT, json!({"error": "conflict"})),
        Error::RateLimited { .. } => {
            json_response(StatusCode::TOO_MANY_REQUESTS, json!({"error": "rate_limited"}))
        }
        Error::Unauthenticated | Error::Forbidden | Error::NotFound => {
            json_response(StatusCode::FORBIDDEN, json!({"error": "forbidden"}))
        }
        other => {
            tracing::warn!(error = %other, "a credential request failed");
            json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "internal"}))
        }
    }
}

#[derive(Deserialize)]
struct OptionsBody {
    kind: CredentialKind,
}

async fn credential_options(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(body) = serde_json::from_slice::<OptionsBody>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match twofa::begin_credential_registration(&ctx, user.actor(), body.kind).await {
        Ok(started) => json_response(
            StatusCode::OK,
            json!({"token": started.token, "options": started.options}),
        ),
        Err(error) => json_error(&error),
    }
}

#[derive(Deserialize)]
struct FinishBody {
    token: String,
    #[serde(default)]
    name: String,
    response: serde_json::Value,
}

async fn credential_finish(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(body) = serde_json::from_slice::<FinishBody>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match twofa::finish_credential_registration(
        &ctx,
        user.actor(),
        &body.token,
        &body.name,
        &body.response.to_string(),
    )
    .await
    {
        Ok(done) => {
            let codes = done.recovery_codes.map(|c| c.expose().to_vec());
            let response = json_response(
                StatusCode::OK,
                json!({"redirect": "/user/settings/security?saved=1", "recovery_codes": codes}),
            );
            rotated(&ctx, &user, response).await
        }
        Err(error) => json_error(&error),
    }
}

#[derive(Default, Deserialize)]
struct RenameForm {
    #[serde(default)]
    name: String,
}

async fn credential_rename(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<RenameForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match twofa::rename_credential(&ctx, user.actor(), id, &form.name).await {
        Ok(()) => Redirect::to("/user/settings/security?saved=1").into_response(),
        Err(Error::Invalid { fields }) => {
            let text = fields.first().and_then(|f| text_for(f.code)).unwrap_or_default();
            let errors = SecurityErrors {
                rename: Some((id, text)),
                ..Default::default()
            };
            security_view(&ctx, &user, &PageQuery::default(), errors).await
        }
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => internal(&error, "a credential could not be renamed"),
    }
}

async fn credential_delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<PasswordForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match twofa::delete_credential(&ctx, user.actor(), id, &Password::new(form.password)).await {
        Ok(()) => {
            rotated(
                &ctx,
                &user,
                Redirect::to("/user/settings/security?saved=1").into_response(),
            )
            .await
        }
        Err(Error::Invalid { .. }) => {
            let errors = SecurityErrors {
                delete: Some((id, i18n::error_text(i18n::current(), cove_core::codes::INCORRECT))),
                ..Default::default()
            };
            security_view(&ctx, &user, &PageQuery::default(), errors).await
        }
        Err(Error::RateLimited { retry_after }) => rate_limited(retry_after),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => internal(&error, "a credential could not be removed"),
    }
}
