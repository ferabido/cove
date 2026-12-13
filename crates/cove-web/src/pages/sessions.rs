//! `/user/settings/sessions` (E04.10): the browsers and devices signed in to the account, and the OAuth
//! applications connected to it, each with its device, address and last use; revoke one or all others.
//! Revoking the session in use signs the browser out.

use askama::Template;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SessionCookieUpdate, SignedInUser};
use cove_core::oauth::{self, GrantQuery};
use cove_core::sessions;
use cove_core::users::UserRef;
use cove_core::{Ctx, Error, PageRequest, SessionId};

use super::shell::Shell;
use crate::render;

/// The most connected applications the page lists.
const MAX_GRANTS: u32 = 100;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/user/settings/sessions", get(sessions_page))
        .route("/user/settings/sessions/{id}/revoke", post(session_revoke))
        .route(
            "/user/settings/sessions/revoke-others",
            post(sessions_revoke_others),
        )
}

struct SessionRow {
    id: i64,
    device: String,
    address: String,
    created: i64,
    last_seen: i64,
    current: bool,
}

struct ConnectedRow {
    id: i64,
    application: String,
    created: i64,
}

#[derive(Template)]
#[template(path = "pages/settings/sessions.html")]
struct SessionsPage {
    shell: Shell,
    saved: bool,
    general_error: Option<String>,
    section: &'static str,
    sessions: Vec<SessionRow>,
    others: bool,
    grants: Vec<ConnectedRow>,
}

async fn sessions_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    query: axum::extract::Query<super::settings::SavedQuery>,
) -> Response {
    let listed = sessions::list_sessions(&ctx, user.actor(), None).await;
    let grants = oauth::list_grants(
        &ctx,
        user.actor(),
        GrantQuery::default(),
        PageRequest::first().with_limit(MAX_GRANTS),
    )
    .await;
    let (Ok(listed), Ok(grants)) = (listed, grants) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let current = user.session().id;
    let rows: Vec<SessionRow> = listed
        .into_iter()
        .map(|session| SessionRow {
            id: session.id.get(),
            device: session.device,
            address: session.address.unwrap_or_default(),
            created: session.created_at.as_unix_millis() / 1000,
            last_seen: session.last_seen_at.as_unix_millis() / 1000,
            current: session.id == current,
        })
        .collect();
    let others = rows.iter().any(|row| !row.current);
    render(&SessionsPage {
        shell: Shell::new(&ctx, user.viewer(), "/user/settings/sessions", "settings").await,
        saved: query.saved.is_some(),
        general_error: None,
        section: "sessions",
        sessions: rows,
        others,
        grants: grants
            .items
            .into_iter()
            .map(|grant| ConnectedRow {
                id: grant.id.get(),
                application: grant.application.name,
                created: grant.created_at.as_unix_millis() / 1000,
            })
            .collect(),
    })
}

async fn session_revoke(State(ctx): State<Ctx>, user: SignedInUser, Path(id): Path<i64>) -> Response {
    let id = SessionId::new(id);
    match sessions::revoke_session(&ctx, user.actor(), id).await {
        Ok(()) if id == user.session().id => {
            let mut response = Redirect::to(cove_auth_web::SIGN_IN_PATH).into_response();
            response.extensions_mut().insert(SessionCookieUpdate::Ended);
            response
        }
        Ok(()) | Err(Error::NotFound) => Redirect::to("/user/settings/sessions?saved=1").into_response(),
        Err(error) => {
            tracing::warn!(%error, "the session could not be revoked");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn sessions_revoke_others(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    match sessions::revoke_sessions_except(
        &ctx,
        user.actor(),
        UserRef::Id(user.id()),
        Some(user.session().id),
    )
    .await
    {
        Ok(_) => Redirect::to("/user/settings/sessions?saved=1").into_response(),
        Err(error) => {
            tracing::warn!(%error, "the other sessions could not be revoked");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
