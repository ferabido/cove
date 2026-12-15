//! Notification e-mail (E13.4): the preferences section of the user settings and the unsubscribe page that
//! the link in every notification mail opens.
//!
//! - `GET`/`POST /user/settings/notifications`: three switches (mentions, participating, watching).
//! - `GET /unsubscribe?token=`: asks for confirmation (a mail scanner that fetches links must not
//!   unsubscribe anyone); `POST /unsubscribe` with `token` does it. The POST is also the one-click request
//!   of RFC 8058 (`List-Unsubscribe=One-Click`, token in the query): the token is the authority, no session
//!   and no CSRF token (see `cove-auth-web`). The service checks the token's signature.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::mail::{self, UpdateMailPreferences};
use cove_core::{Ctx, Error};
use serde::Deserialize;

use super::shell::Shell;
use crate::render;

const MAX_BODY_BYTES: usize = 8 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/user/settings/notifications", get(page).post(save))
        .route("/unsubscribe", get(unsubscribe_page).post(unsubscribe_do))
}

#[derive(Template)]
#[template(path = "pages/settings/mail_notifications.html")]
struct PreferencesPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    mail_enabled: bool,
    mentions: bool,
    participating: bool,
    watching: bool,
}

#[derive(Deserialize)]
struct SavedQuery {
    saved: Option<String>,
}

async fn page(State(ctx): State<Ctx>, user: SignedInUser, Query(q): Query<SavedQuery>) -> Response {
    let Ok(prefs) = mail::get_mail_preferences(&ctx, user.actor()).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    render(&PreferencesPage {
        shell: Shell::new(&ctx, user.viewer(), "/user/settings/notifications", "settings").await,
        saved: q.saved.is_some(),
        general_error: None,
        section: "notifications",
        mail_enabled: ctx.mail_enabled(),
        mentions: prefs.mentions,
        participating: prefs.participating,
        watching: prefs.watching,
    })
}

#[derive(Default, Deserialize)]
struct PreferencesForm {
    #[serde(default)]
    mentions: Option<String>,
    #[serde(default)]
    participating: Option<String>,
    #[serde(default)]
    watching: Option<String>,
}

async fn save(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(form) = serde_urlencoded::from_bytes::<PreferencesForm>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // An unchecked box is absent from the form: every class is set, on or off.
    let input = UpdateMailPreferences {
        mentions: Some(form.mentions.is_some()),
        participating: Some(form.participating.is_some()),
        watching: Some(form.watching.is_some()),
    };
    if let Err(error) = mail::update_mail_preferences(&ctx, user.actor(), input).await {
        tracing::warn!(%error, "the mail preferences could not be saved");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    Redirect::to("/user/settings/notifications?saved=1").into_response()
}

#[derive(PartialEq)]
pub(crate) enum UnsubscribeState {
    Confirm,
    Done,
    Invalid,
}

#[derive(Template)]
#[template(path = "pages/auth/unsubscribe.html")]
struct UnsubscribePage {
    shell: Shell,
    state: UnsubscribeState,
    token: String,
    repository: String,
    number: i64,
    title: String,
}

#[derive(Deserialize)]
struct TokenQuery {
    #[serde(default)]
    token: String,
}

fn answer(
    ctx: &Ctx,
    viewer: &Viewer,
    state: UnsubscribeState,
    token: String,
    target: Option<mail::UnsubscribeTarget>,
) -> Response {
    let (repository, number, title) = target
        .map(|t| (t.repository, t.number, t.title))
        .unwrap_or_default();
    let invalid = state == UnsubscribeState::Invalid;
    let mut response = render(&UnsubscribePage {
        shell: Shell::minimal(ctx, viewer.csrf().as_str()),
        state,
        token,
        repository,
        number,
        title,
    });
    if invalid {
        *response.status_mut() = StatusCode::NOT_FOUND;
    }
    response
}

async fn unsubscribe_page(State(ctx): State<Ctx>, viewer: Viewer, Query(q): Query<TokenQuery>) -> Response {
    match mail::unsubscribe::describe(&ctx, &q.token).await {
        Ok(target) if target.muted => answer(&ctx, &viewer, UnsubscribeState::Done, q.token, Some(target)),
        Ok(target) => answer(&ctx, &viewer, UnsubscribeState::Confirm, q.token, Some(target)),
        Err(Error::NotFound) => answer(&ctx, &viewer, UnsubscribeState::Invalid, String::new(), None),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[derive(Default, Deserialize)]
struct UnsubscribeForm {
    #[serde(default)]
    token: String,
}

async fn unsubscribe_do(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Query(q): Query<TokenQuery>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    // The page posts the token in the body; the one-click request has it in the URL (and
    // `List-Unsubscribe=One-Click` in the body).
    let form = serde_urlencoded::from_bytes::<UnsubscribeForm>(&body).unwrap_or_default();
    let token = if form.token.is_empty() {
        q.token
    } else {
        form.token
    };
    match mail::unsubscribe::unsubscribe(&ctx, &token).await {
        Ok(target) => answer(&ctx, &viewer, UnsubscribeState::Done, token, Some(target)),
        Err(Error::NotFound) => answer(&ctx, &viewer, UnsubscribeState::Invalid, String::new(), None),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
