//! Sign-in and linking through external providers (E04.12): the routes `GET /user/oauth2/{id}` (start),
//! `GET /user/oauth2/{id}/callback` (the provider's redirect back) and `POST /user/oauth2/{id}/link` (start
//! linking the signed-in user's account). The rules are in `cove_core::auth_sources`.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, Request, State};
use axum::response::{IntoResponse, Redirect, Response};
use cove_core::Error;
use cove_core::auth_sources::{self, CompleteExternal, ExternalLoginOutcome, ExternalLoginStart};
use cove_core::codes;
use http::{HeaderValue, StatusCode, header};

use crate::extract::SignedInUser;
use crate::layer::{Resolved, append_cookie};
use crate::pages::{page, query_field, safe_redirect, session_redirect};
use crate::renderer::AuthPage;
use crate::texts::Texts;
use crate::{AuthWeb, REDIRECT_PARAMETER};

/// How long the browser keeps the binding cookie: the lifetime of the state.
const BINDING_LIFETIME: std::time::Duration = std::time::Duration::from_secs(600);

fn start_response(auth: &AuthWeb, start: ExternalLoginStart) -> Response {
    let mode = auth.config().cookies;
    let mut response = Redirect::to(&start.redirect_url).into_response();
    append_cookie(
        &mut response,
        mode.set_cookie(mode.external_cookie(), &start.binding, Some(BINDING_LIFETIME)),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn failure_text(t: &'static Texts, error: &Error) -> &'static str {
    match error {
        Error::Conflict { code } => match *code {
            c if c == codes::PROVIDER_UNAVAILABLE || c == codes::NO_HTTP_CLIENT => t.external_unavailable,
            c if c == codes::REGISTRATION_NOT_ALLOWED => t.external_registration_closed,
            c if c == codes::EMAIL_NOT_VERIFIED => t.external_email_unverified,
            c if c == codes::EMAIL_TAKEN => t.external_email_taken,
            c if c == codes::GROUP_REQUIRED => t.external_group_required,
            c if c == codes::AWAITING_APPROVAL => t.external_awaiting_approval,
            c if c == codes::IDENTITY_TAKEN => t.external_identity_taken,
            c if c == codes::IDENTITY_EXISTS => t.external_identity_exists,
            _ => t.external_failed,
        },
        _ => t.external_failed,
    }
}

fn failure(auth: &AuthWeb, t: &'static Texts, error: &Error) -> Response {
    let (status, text) = match error {
        Error::Internal => {
            tracing::error!(%error, "an external sign-in failed");
            (StatusCode::INTERNAL_SERVER_ERROR, t.failed)
        }
        Error::Conflict { code } if *code == codes::AWAITING_APPROVAL => {
            (StatusCode::OK, failure_text(t, error))
        }
        Error::Conflict { code }
            if *code == codes::PROVIDER_UNAVAILABLE || *code == codes::NO_HTTP_CLIENT =>
        {
            (StatusCode::BAD_GATEWAY, failure_text(t, error))
        }
        Error::Conflict { .. } | Error::Forbidden => (StatusCode::FORBIDDEN, failure_text(t, error)),
        _ => (StatusCode::UNAUTHORIZED, failure_text(t, error)),
    };
    let mut response = page(
        auth.renderer(),
        status,
        AuthPage::Message {
            texts: t,
            title: t.external_title,
            id: "external-error",
            text,
            error: status != StatusCode::OK,
        },
        true,
    );
    // The binding cookie is single-use too.
    let mode = auth.config().cookies;
    append_cookie(&mut response, mode.delete_cookie(mode.external_cookie()));
    response
}

/// `GET /user/oauth2/{id}`: sends the browser to the provider.
pub(crate) async fn start(State(auth): State<AuthWeb>, Path(id): Path<i64>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let t = auth.texts(&parts.headers);
    let redirect_to = safe_redirect(query_field(parts.uri.query(), REDIRECT_PARAMETER).as_deref());
    match auth_sources::begin_external_login(auth.ctx(), id, &redirect_to).await {
        Ok(start) => start_response(&auth, start),
        Err(Error::NotFound) => failure(&auth, t, &Error::Unauthenticated),
        Err(error) => failure(&auth, t, &error),
    }
}

/// `POST /user/oauth2/{id}/link`: sends the signed-in user to the provider to link the account.
pub(crate) async fn link(
    State(auth): State<AuthWeb>,
    user: SignedInUser,
    Path(id): Path<i64>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let t = auth.texts(&parts.headers);
    let bytes = axum::body::to_bytes(body, 16 * 1024).await.unwrap_or_default();
    let redirect_to = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&bytes)
        .ok()
        .and_then(|fields| {
            fields
                .into_iter()
                .find(|(k, _)| k == REDIRECT_PARAMETER)
                .map(|(_, v)| v)
        });
    let redirect_to = safe_redirect(redirect_to.as_deref());
    match auth_sources::begin_external_link(auth.ctx(), user.actor(), id, &redirect_to).await {
        Ok(start) => start_response(&auth, start),
        Err(error) => failure(&auth, t, &error),
    }
}

/// `GET /user/oauth2/{id}/callback`: the provider's redirect back.
pub(crate) async fn callback(
    State(auth): State<AuthWeb>,
    Path(_id): Path<i64>,
    request: Request,
) -> Response {
    let (parts, _) = request.into_parts();
    let t = auth.texts(&parts.headers);
    let Some(resolved) = parts.extensions.get::<Resolved>().cloned() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let query = parts.uri.query();
    let mode = auth.config().cookies;
    let binding = crate::cookies::get(&parts.headers, mode.external_cookie()).unwrap_or_default();
    let mut input = CompleteExternal::new(
        query_field(query, "state").unwrap_or_default(),
        query_field(query, "code"),
        binding.to_owned(),
    );
    input.error = query_field(query, "error");
    input.client = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    input.user_agent = parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    input.previous = resolved.session_value.clone();
    input.signed_in_user = resolved.actor.user_id();
    match auth_sources::complete_external_login(auth.ctx(), input).await {
        Ok(ExternalLoginOutcome::SignedIn {
            signed_in,
            redirect_to,
            ..
        }) => {
            let mut response = session_redirect(&auth, &signed_in, &safe_redirect(Some(&redirect_to)));
            append_cookie(&mut response, mode.delete_cookie(mode.external_cookie()));
            response
        }
        Ok(ExternalLoginOutcome::SecondFactor { pending, redirect_to }) => {
            // The provider vouched for the person, and the instance asks for the second factor of such
            // sign-ins (`two_factor_external`): the same page as after a password.
            let query =
                serde_urlencoded::to_string([(REDIRECT_PARAMETER, safe_redirect(Some(&redirect_to)))])
                    .unwrap_or_default();
            let mut response =
                Redirect::to(&format!("{}?{query}", crate::SECOND_FACTOR_PATH)).into_response();
            append_cookie(
                &mut response,
                mode.set_cookie(
                    mode.second_factor_cookie(),
                    pending.secret.expose(),
                    Some(cove_core::twofa::CHALLENGE_LIFETIME),
                ),
            );
            append_cookie(&mut response, mode.delete_cookie(mode.external_cookie()));
            response
        }
        Ok(ExternalLoginOutcome::Linked { redirect_to, .. }) => {
            let mut response = Redirect::to(&safe_redirect(Some(&redirect_to))).into_response();
            append_cookie(&mut response, mode.delete_cookie(mode.external_cookie()));
            response
        }
        Ok(_) => failure(&auth, t, &Error::Internal),
        Err(error) => failure(&auth, t, &error),
    }
}
