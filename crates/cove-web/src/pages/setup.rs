//! First-run setup (E04.5): `/-/setup` while the instance has no administrator. It asks for the one-time
//! token printed at start, creates the administrator, stores the instance name and the base URL, signs the
//! new administrator in and leads to the dashboard. Afterwards the page is gone (404 with a pointer to the
//! sign-in page). Every other page leads here while the setup is open (see `crate::setup_guard`).

use std::net::SocketAddr;

use askama::Template;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Extension, Router};
use cove_auth_web::Viewer;
use cove_core::sessions::{self, SignIn};
use cove_core::setup::{self, SetupInput};
use cove_core::users::{CreateUser, Credentials, Password};
use cove_core::{Ctx, Error, codes};
use serde::Deserialize;

use super::shell::Shell;
use crate::i18n::{self, Locale};
use crate::{WebState, render};

/// The path of the setup page.
pub(crate) const SETUP_PATH: &str = "/-/setup";
const MAX_BODY_BYTES: usize = 16 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route(SETUP_PATH, get(page).post(submit))
}

#[derive(Default)]
struct Errors {
    token: Option<String>,
    name: Option<String>,
    email: Option<String>,
    password: Option<String>,
    password_confirm: Option<String>,
    instance_name: Option<String>,
    base_url: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/setup/form.html")]
struct SetupPage {
    shell: Shell,
    name: String,
    email: String,
    instance_name: String,
    base_url: String,
    errors: Errors,
    general_error: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/setup/done.html")]
struct SetupDone {
    shell: Shell,
}

#[derive(Default, Deserialize)]
struct SetupForm {
    #[serde(default)]
    token: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    password_confirm: String,
    #[serde(default)]
    instance_name: String,
    #[serde(default)]
    base_url: String,
}

/// The page that says the setup is over: `404`.
fn gone(ctx: &Ctx, viewer: &Viewer) -> Response {
    let shell = Shell::minimal(ctx, viewer.csrf().as_str());
    let mut response = render(&SetupDone { shell });
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

/// Whether the setup is open: an administrator is missing and this instance has a token.
async fn open(ctx: &Ctx, state: &WebState) -> bool {
    state.setup.is_some() && setup::setup_needed(ctx).await.unwrap_or(false)
}

async fn page(State(ctx): State<Ctx>, Extension(state): Extension<WebState>, viewer: Viewer) -> Response {
    if !open(&ctx, &state).await {
        return gone(&ctx, &viewer);
    }
    render(&SetupPage {
        shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
        name: String::new(),
        email: String::new(),
        instance_name: String::new(),
        base_url: ctx.base_url(),
        errors: Errors::default(),
        general_error: None,
    })
}

async fn submit(
    State(ctx): State<Ctx>,
    Extension(state): Extension<WebState>,
    viewer: Viewer,
    headers: HeaderMap,
    client: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Bytes,
) -> Response {
    let Some(token) = state.setup.as_deref().filter(|_| body.len() <= MAX_BODY_BYTES) else {
        return gone(&ctx, &viewer);
    };
    let Ok(form) = serde_urlencoded::from_bytes::<SetupForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let locale = Locale::for_request(&headers);
    let mut errors = Errors::default();
    let mut general = None;
    if form.password != form.password_confirm {
        errors.password_confirm = Some(locale.t("setup.password_mismatch").into_owned());
    } else {
        let input = SetupInput {
            token: form.token.clone(),
            admin: CreateUser {
                name: form.name.trim().to_owned(),
                email: form.email.trim().to_owned(),
                password: Some(Password::new(form.password.clone())),
                ..Default::default()
            },
            instance_name: Some(form.instance_name.clone()),
            base_url: Some(form.base_url.clone()),
        };
        match setup::complete_setup(&ctx, token, input).await {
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
            Err(Error::Conflict { code }) if code == codes::ADMIN_EXISTS => return gone(&ctx, &viewer),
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
                        "token" => errors.token = text,
                        "name" => errors.name = text,
                        "email" => errors.email = text,
                        "password" => errors.password = text,
                        "instance_name" => errors.instance_name = text,
                        "base_url" => errors.base_url = text,
                        _ => general = text,
                    }
                }
            }
            Err(other) => general = Some(i18n::error_message(locale, &other)),
        }
    }
    let mut response = render(&SetupPage {
        shell: Shell::minimal(&ctx, viewer.csrf().as_str()),
        name: form.name,
        email: form.email,
        instance_name: form.instance_name,
        base_url: form.base_url,
        errors,
        general_error: general,
    });
    // 422, not 403: a 403 would be turned into the generic error page, and the form shows what is wrong.
    *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    response
}

/// Signs the new account in and leads to the dashboard (the sign-in page when that fails).
pub(crate) async fn signed_in(
    ctx: &Ctx,
    state: &WebState,
    login: &str,
    password: &str,
    client: Option<std::net::IpAddr>,
) -> Response {
    let credentials = Credentials {
        login: login.to_owned(),
        password: Password::new(password.to_owned()),
    };
    let signed = sessions::sign_in(
        ctx,
        &cove_core::Actor::Anonymous,
        SignIn::new(credentials, client),
    )
    .await;
    let mut response = Redirect::to("/").into_response();
    match signed {
        Ok(signed) => {
            for cookie in state.auth.session_cookies(signed.secret.expose()) {
                response.headers_mut().append(header::SET_COOKIE, cookie);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "the new administrator could not be signed in after the setup");
            response = Redirect::to(cove_auth_web::SIGN_IN_PATH).into_response();
        }
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}
