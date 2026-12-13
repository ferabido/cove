//! Registration `/user/sign_up` (E04.6) on the registration service. With the policy `closed` the page is
//! gone (404); with `open` the new account is signed in; with `approval` the page says that an
//! administrator has to approve the account first.

use std::net::SocketAddr;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use cove_auth_web::Viewer;
use cove_core::users::{self, Password, Register, RegistrationPolicy};
use cove_core::{Actor, Ctx, Error, codes};
use serde::Deserialize;

use super::setup::signed_in;
use super::shell::Shell;
use crate::i18n;
use crate::{WebState, render};

/// The path of the registration page.
pub(crate) const SIGN_UP_PATH: &str = "/user/sign_up";
const MAX_BODY_BYTES: usize = 16 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route(SIGN_UP_PATH, get(page).post(submit))
}

#[derive(Default)]
struct Errors {
    name: Option<String>,
    email: Option<String>,
    display_name: Option<String>,
    password: Option<String>,
    password_confirm: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/auth/sign_up.html")]
struct SignUpPage {
    shell: Shell,
    name: String,
    email: String,
    display_name: String,
    /// The account will wait for approval.
    approval: bool,
    errors: Errors,
    general_error: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/auth/sign_up_pending.html")]
struct PendingPage {
    shell: Shell,
}

#[derive(Template)]
#[template(path = "pages/auth/sign_up_closed.html")]
struct ClosedPage {
    shell: Shell,
}

#[derive(Default, Deserialize)]
struct SignUpForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    password_confirm: String,
}

fn closed(ctx: &Ctx, viewer: &Viewer) -> Response {
    let mut response = render(&ClosedPage {
        shell: Shell::minimal(ctx, viewer.csrf().as_str()),
    });
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

async fn page(State(ctx): State<Ctx>, viewer: Viewer) -> Response {
    if viewer.is_signed_in() {
        return Redirect::to("/").into_response();
    }
    let policy = users::registration_policy(&ctx);
    if policy == RegistrationPolicy::Closed {
        return closed(&ctx, &viewer);
    }
    render(&SignUpPage {
        shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
        name: String::new(),
        email: String::new(),
        display_name: String::new(),
        approval: policy == RegistrationPolicy::Approval,
        errors: Errors::default(),
        general_error: None,
    })
}

async fn submit(
    State(ctx): State<Ctx>,
    Extension(state): Extension<WebState>,
    viewer: Viewer,
    client: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Bytes,
) -> Response {
    if viewer.is_signed_in() {
        return Redirect::to("/").into_response();
    }
    let policy = users::registration_policy(&ctx);
    if policy == RegistrationPolicy::Closed {
        return closed(&ctx, &viewer);
    }
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<SignUpForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let locale = i18n::current();
    let mut errors = Errors::default();
    let mut general = None;
    if form.password != form.password_confirm {
        errors.password_confirm = Some(locale.t("setup.password_mismatch").into_owned());
    } else {
        let input = Register {
            name: form.name.trim().to_owned(),
            email: form.email.trim().to_owned(),
            display_name: Some(form.display_name.clone()).filter(|d| !d.trim().is_empty()),
            password: Password::new(form.password.clone()),
        };
        match users::register(&ctx, &Actor::Anonymous, input).await {
            Ok(done) if done.pending_approval => {
                return render(&PendingPage {
                    shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
                });
            }
            Ok(_) => {
                return signed_in(
                    &ctx,
                    &state,
                    form.name.trim(),
                    &form.password,
                    client.map(|c| c.0.0.ip()),
                )
                .await;
            }
            Err(Error::Conflict { code }) if code == codes::NAME_TAKEN => {
                errors.name = Some(i18n::error_text(locale, code));
            }
            Err(Error::Conflict { code }) if code == codes::EMAIL_TAKEN => {
                errors.email = Some(i18n::error_text(locale, code));
            }
            Err(Error::Invalid { fields }) => {
                for field in fields {
                    let text = Some(i18n::error_text(locale, field.code));
                    match field.field.as_ref() {
                        "name" => errors.name = text,
                        "email" => errors.email = text,
                        "display_name" => errors.display_name = text,
                        "password" => errors.password = text,
                        _ => general = text,
                    }
                }
            }
            Err(Error::Forbidden) => return closed(&ctx, &viewer),
            Err(other) => general = Some(i18n::error_message(locale, &other)),
        }
    }
    let mut response = render(&SignUpPage {
        shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
        name: form.name,
        email: form.email,
        display_name: form.display_name,
        approval: policy == RegistrationPolicy::Approval,
        errors,
        general_error: general,
    });
    // 422, not 403: a 403 would be turned into the generic error page, and the form shows what is wrong.
    *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    response
}
