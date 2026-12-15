//! Account e-mail pages (E13.5) on `cove_core::mail`:
//!
//! | Path | |
//! |---|---|
//! | `/forgot-password` | `GET` the form, `POST` asks for a reset link; the answer is the same whether or not an account has the address |
//! | `/reset-password?token=` | `GET` the form (or "link does not work"), `POST` (`token`, `password`, `password_confirm`) sets the password |
//! | `/verify-email?token=` | `GET` asks to confirm, `POST` (`token`) confirms the address; a mail scanner's `GET` changes nothing |
//! | `/user/settings/emails` | the addresses of the user: add, make primary, remove, send the link again, visibility |
//!
//! The pages hold no rule: links are single use and expire in the service.

use std::net::SocketAddr;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::mail;
use cove_core::users::{Password, UserRef};
use cove_core::{Actor, Ctx, Error};
use serde::Deserialize;

use super::shell::Shell;
use crate::i18n;
use crate::render;

const MAX_BODY_BYTES: usize = 16 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/forgot-password", get(forgot_page).post(forgot_submit))
        .route("/reset-password", get(reset_page).post(reset_submit))
        .route("/verify-email", get(verify_page).post(verify_submit))
        .route("/user/settings/emails", get(emails_page).post(email_add))
        .route("/user/settings/emails/{id}/primary", post(email_primary))
        .route("/user/settings/emails/{id}/delete", post(email_delete))
        .route("/user/settings/emails/{id}/resend", post(email_resend))
        .route("/user/settings/emails/{id}/visibility", post(email_visibility))
}

#[derive(Template)]
#[template(path = "pages/auth/mail_message.html")]
struct MessagePage {
    shell: Shell,
    title: String,
    text: String,
    is_error: bool,
    id: &'static str,
    link: Option<(String, String)>,
}

fn message(
    ctx: &Ctx,
    viewer: &Viewer,
    status: StatusCode,
    title_key: &str,
    text_key: &str,
    id: &'static str,
    link: Option<(&str, &str)>,
) -> Response {
    let locale = i18n::current();
    let mut response = render(&MessagePage {
        shell: Shell::minimal(ctx, viewer.csrf().as_str()),
        title: locale.t(title_key).into_owned(),
        text: locale.t(text_key).into_owned(),
        is_error: !status.is_success(),
        id,
        link: link.map(|(label, url)| (locale.t(label).into_owned(), url.to_owned())),
    });
    *response.status_mut() = status;
    response
}

fn invalid_link(ctx: &Ctx, viewer: &Viewer) -> Response {
    message(
        ctx,
        viewer,
        StatusCode::NOT_FOUND,
        "account_mail.link_invalid_title",
        "account_mail.link_invalid",
        "link-invalid",
        Some(("account_mail.forgot_link", "/forgot-password")),
    )
}

#[derive(Deserialize)]
struct TokenQuery {
    #[serde(default)]
    token: String,
}

// ---------------------------------------------------------------------------------------------------
// Forgot password

#[derive(Template)]
#[template(path = "pages/auth/forgot_password.html")]
struct ForgotPage {
    shell: Shell,
    error: Option<String>,
}

async fn forgot_page(State(ctx): State<Ctx>, viewer: Viewer) -> Response {
    if !ctx.mail_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    render(&ForgotPage {
        shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
        error: None,
    })
}

#[derive(Default, Deserialize)]
struct ForgotForm {
    #[serde(default)]
    email: String,
}

async fn forgot_submit(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    client: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Bytes,
) -> Response {
    if !ctx.mail_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<ForgotForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let source = client.map(|c| c.0.0.ip());
    match mail::request_password_reset(&ctx, &Actor::Anonymous, &form.email, source).await {
        // The same answer whether or not an account has the address.
        Ok(()) => message(
            &ctx,
            &viewer,
            StatusCode::OK,
            "account_mail.forgot_sent_title",
            "account_mail.forgot_sent",
            "forgot-sent",
            None,
        ),
        Err(Error::RateLimited { .. }) => {
            let mut response = render(&ForgotPage {
                shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
                error: Some(i18n::current().t("account_mail.too_many").into_owned()),
            });
            *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            response
        }
        Err(Error::Conflict { .. }) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::error!(%error, "a password reset request failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Reset password

#[derive(Template)]
#[template(path = "pages/auth/reset_password.html")]
struct ResetPage {
    shell: Shell,
    token: String,
    error: Option<String>,
}

async fn reset_page(State(ctx): State<Ctx>, viewer: Viewer, Query(q): Query<TokenQuery>) -> Response {
    match mail::check_password_reset(&ctx, &q.token).await {
        Ok(()) => render(&ResetPage {
            shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
            token: q.token,
            error: None,
        }),
        Err(Error::NotFound) => invalid_link(&ctx, &viewer),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Default, Deserialize)]
struct ResetForm {
    #[serde(default)]
    token: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    password_confirm: String,
}

async fn reset_submit(State(ctx): State<Ctx>, viewer: Viewer, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<ResetForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let locale = i18n::current();
    let again = |error: String| {
        let mut response = render(&ResetPage {
            shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
            token: form.token.clone(),
            error: Some(error),
        });
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        response
    };
    if form.password != form.password_confirm {
        return again(locale.t("setup.password_mismatch").into_owned());
    }
    match mail::reset_password(
        &ctx,
        &Actor::Anonymous,
        &form.token,
        Password::new(form.password.clone()),
    )
    .await
    {
        Ok(()) => message(
            &ctx,
            &viewer,
            StatusCode::OK,
            "account_mail.reset_done_title",
            "account_mail.reset_done",
            "reset-done",
            Some(("account_mail.sign_in", "/user/login")),
        ),
        Err(Error::NotFound) => invalid_link(&ctx, &viewer),
        Err(Error::Invalid { fields }) => {
            let text = fields
                .first()
                .map(|f| i18n::error_text(locale, f.code))
                .unwrap_or_default();
            again(text)
        }
        Err(error) => {
            tracing::error!(%error, "a password reset failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Verify an address

#[derive(Template)]
#[template(path = "pages/auth/verify_email.html")]
struct VerifyPage {
    shell: Shell,
    token: String,
    email: String,
}

async fn verify_page(State(ctx): State<Ctx>, viewer: Viewer, Query(q): Query<TokenQuery>) -> Response {
    match mail::describe_verification(&ctx, &q.token).await {
        Ok(info) => render(&VerifyPage {
            shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
            token: q.token,
            email: info.email,
        }),
        Err(Error::NotFound) => message(
            &ctx,
            &viewer,
            StatusCode::NOT_FOUND,
            "account_mail.link_invalid_title",
            "account_mail.link_invalid",
            "link-invalid",
            None,
        ),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Default, Deserialize)]
struct TokenForm {
    #[serde(default)]
    token: String,
}

async fn verify_submit(State(ctx): State<Ctx>, viewer: Viewer, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<TokenForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match mail::verify_email_address(&ctx, &form.token).await {
        Ok(_) => message(
            &ctx,
            &viewer,
            StatusCode::OK,
            "account_mail.verify_done_title",
            "account_mail.verify_done",
            "verify-done",
            Some(("emails.title", "/user/settings/emails")),
        ),
        Err(Error::NotFound) => message(
            &ctx,
            &viewer,
            StatusCode::NOT_FOUND,
            "account_mail.link_invalid_title",
            "account_mail.link_invalid",
            "link-invalid",
            None,
        ),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

// ---------------------------------------------------------------------------------------------------
// Settings

struct AddressView {
    id: i64,
    email: String,
    primary: bool,
    verified: bool,
    public: bool,
}

#[derive(Template)]
#[template(path = "pages/settings/emails.html")]
struct EmailsPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    mail_enabled: bool,
    addresses: Vec<AddressView>,
    note: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct NoteQuery {
    note: Option<String>,
}

async fn show(
    ctx: &Ctx,
    user: &SignedInUser,
    note: Option<String>,
    error: Option<String>,
    status: StatusCode,
) -> Response {
    let Ok(list) = mail::list_email_addresses(ctx, user.actor(), UserRef::Id(user.id())).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut response = render(&EmailsPage {
        shell: Shell::new(ctx, user.viewer(), "/user/settings/emails", "settings").await,
        saved: false,
        general_error: None,
        section: "emails",
        mail_enabled: ctx.mail_enabled(),
        addresses: list
            .into_iter()
            .map(|a| AddressView {
                id: a.id,
                email: a.email,
                primary: a.primary,
                verified: a.verified,
                public: a.public,
            })
            .collect(),
        note,
        error,
    });
    *response.status_mut() = status;
    response
}

async fn emails_page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<NoteQuery>) -> Response {
    let locale = i18n::current();
    let note = q.note.as_deref().and_then(|key| match key {
        "added" => Some(locale.t("emails.added").into_owned()),
        "sent" => Some(locale.t("emails.sent").into_owned()),
        "changed" => Some(locale.t("emails.changed").into_owned()),
        _ => None,
    });
    show(&ctx, &user, note, None, StatusCode::OK).await
}

#[derive(Default, Deserialize)]
struct AddForm {
    #[serde(default)]
    email: String,
}

async fn email_add(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<AddForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match mail::add_email_address(&ctx, user.actor(), UserRef::Id(user.id()), &form.email).await {
        Ok(_) => Redirect::to("/user/settings/emails?note=added").into_response(),
        Err(error @ (Error::Conflict { .. } | Error::Invalid { .. })) => {
            let text = i18n::error_message(i18n::current(), &error);
            show(&ctx, &user, None, Some(text), StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(error) => {
            tracing::warn!(%error, "an address could not be added");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn change(ctx: &Ctx, user: &SignedInUser, result: Result<(), Error>, note: &str) -> Response {
    match result {
        Ok(()) => Redirect::to(&format!("/user/settings/emails?note={note}")).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(error @ (Error::Conflict { .. } | Error::RateLimited { .. })) => {
            let text = i18n::error_message(i18n::current(), &error);
            show(ctx, user, None, Some(text), StatusCode::CONFLICT).await
        }
        Err(error) => {
            tracing::warn!(%error, "an address could not be changed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn email_primary(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    let result = mail::set_primary_email_address(&ctx, user.actor(), UserRef::Id(user.id()), id).await;
    change(&ctx, &user, result, "changed").await
}

async fn email_delete(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    let result = mail::remove_email_address(&ctx, user.actor(), UserRef::Id(user.id()), id).await;
    change(&ctx, &user, result, "changed").await
}

async fn email_resend(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    let result = mail::resend_verification(&ctx, user.actor(), UserRef::Id(user.id()), id).await;
    change(&ctx, &user, result, "sent").await
}

#[derive(Default, Deserialize)]
struct VisibilityForm {
    #[serde(default)]
    public: String,
}

async fn email_visibility(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<VisibilityForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let result = mail::set_email_address_visibility(
        &ctx,
        user.actor(),
        UserRef::Id(user.id()),
        id,
        form.public == "1",
    )
    .await;
    change(&ctx, &user, result, "changed").await
}
