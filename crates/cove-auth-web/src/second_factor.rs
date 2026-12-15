//! The second step of the sign-in and the passkey sign-in (E04.8, E04.9): the form that takes a code, and the
//! JSON endpoints the web UI's script uses for WebAuthn.

use std::net::SocketAddr;

use axum::body::{Bytes, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::response::{IntoResponse, Redirect, Response};
use cove_core::Error;
use cove_core::sessions;
use cove_core::twofa::{self, SecondFactorAnswer};
use http::{HeaderMap, HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::json;

use crate::extract::CsrfToken;
use crate::layer::{Resolved, append_cookie};
use crate::pages::{page, query_field, safe_redirect, session_redirect, set_session_cookies};
use crate::renderer::AuthPage;
use crate::texts::{self, Texts};
use crate::{AuthWeb, REDIRECT_PARAMETER, SIGN_IN_PATH, cookies};

const MAX_BODY_BYTES: usize = 64 * 1024;

fn pending_cookie(auth: &AuthWeb, headers: &HeaderMap) -> Option<String> {
    cookies::get(headers, auth.config().cookies.second_factor_cookie()).map(str::to_owned)
}

fn client(parts: &http::request::Parts) -> Option<std::net::IpAddr> {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip())
}

fn user_agent(parts: &http::request::Parts) -> Option<&str> {
    parts
        .headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
}

fn render(
    auth: &AuthWeb,
    status: StatusCode,
    t: &'static Texts,
    csrf: &CsrfToken,
    redirect_to: &str,
    methods: twofa::Methods,
    error: Option<&str>,
) -> Response {
    page(
        auth.renderer(),
        status,
        AuthPage::SecondFactor {
            texts: t,
            csrf,
            redirect_to,
            code: methods.code,
            webauthn: methods.webauthn,
            error,
        },
        true,
    )
}

/// The sign-in page with a message, for a pending sign-in that is gone; removes the cookie.
async fn start_over(auth: &AuthWeb, t: &'static Texts, csrf: &CsrfToken, redirect_to: &str) -> Response {
    let mode = auth.config().cookies;
    let (sources, local_form) = crate::pages::sign_in_context(auth, true).await;
    let mut response = page(
        auth.renderer(),
        StatusCode::UNAUTHORIZED,
        AuthPage::SignIn {
            texts: t,
            csrf,
            login: "",
            redirect_to,
            error: Some(t.second_factor_expired),
            sources: &sources,
            local_form,
        },
        true,
    );
    append_cookie(&mut response, mode.delete_cookie(mode.second_factor_cookie()));
    response
}

/// `GET /user/login/second-factor`.
pub(crate) async fn page_handler(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let t = texts::for_request(&parts.headers);
    let Some(resolved) = parts.extensions.get::<Resolved>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let csrf = CsrfToken::new(resolved.csrf.clone());
    let redirect_to = safe_redirect(query_field(parts.uri.query(), REDIRECT_PARAMETER).as_deref());
    let Some(token) = pending_cookie(&auth, &parts.headers) else {
        return Redirect::to(SIGN_IN_PATH).into_response();
    };
    match twofa::pending_sign_in(auth.ctx(), &token).await {
        Ok((_, methods)) => render(&auth, StatusCode::OK, t, &csrf, &redirect_to, methods, None),
        Err(Error::Unauthenticated) => start_over(&auth, t, &csrf, &redirect_to).await,
        Err(error) => {
            tracing::error!(%error, "could not look up a pending sign-in");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Deserialize)]
struct CodeForm {
    #[serde(default)]
    code: String,
    #[serde(default)]
    redirect_to: Option<String>,
}

/// `POST /user/login/second-factor`.
pub(crate) async fn answer(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let t = texts::for_request(&parts.headers);
    let Some(resolved) = parts.extensions.get::<Resolved>().cloned() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let csrf = CsrfToken::new(resolved.csrf.clone());
    let Ok(bytes) = to_bytes(body, 16 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(form) = serde_urlencoded::from_bytes::<CodeForm>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let redirect_to = safe_redirect(form.redirect_to.as_deref());
    let Some(token) = pending_cookie(&auth, &parts.headers) else {
        return start_over(&auth, t, &csrf, &redirect_to).await;
    };
    let result = sessions::complete_second_factor(
        auth.ctx(),
        &token,
        SecondFactorAnswer::Code(form.code),
        client(&parts),
        user_agent(&parts),
        resolved.session_value.as_deref(),
    )
    .await;
    match result {
        Ok(signed) => session_redirect(&auth, &signed, &redirect_to),
        Err(Error::Unauthenticated) => match twofa::pending_sign_in(auth.ctx(), &token).await {
            Ok((_, methods)) => render(
                &auth,
                StatusCode::UNAUTHORIZED,
                t,
                &csrf,
                &redirect_to,
                methods,
                Some(t.wrong_code),
            ),
            Err(_) => start_over(&auth, t, &csrf, &redirect_to).await,
        },
        Err(Error::RateLimited { retry_after }) => {
            let mut response = start_over(&auth, t, &csrf, &redirect_to).await;
            *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            if let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        Err(Error::Forbidden) => start_over(&auth, t, &csrf, &redirect_to).await,
        Err(error) => {
            tracing::error!(%error, "the second factor could not be checked");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

fn json_response(status: StatusCode, value: serde_json::Value) -> Response {
    let mut response = (status, value.to_string()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn refused() -> Response {
    json_response(StatusCode::UNAUTHORIZED, json!({"error": "refused"}))
}

fn failure(error: &Error) -> Response {
    match error {
        Error::Unauthenticated | Error::NotFound | Error::Forbidden => refused(),
        Error::RateLimited { retry_after } => {
            let mut response = json_response(StatusCode::TOO_MANY_REQUESTS, json!({"error": "rate_limited"}));
            if let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().max(1).to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response
        }
        other => {
            tracing::error!(error = %other, "a WebAuthn request failed");
            json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "internal"}))
        }
    }
}

/// `POST /user/login/second-factor/webauthn/options`.
pub(crate) async fn webauthn_options(State(auth): State<AuthWeb>, headers: HeaderMap) -> Response {
    let Some(token) = pending_cookie(&auth, &headers) else {
        return refused();
    };
    match twofa::begin_second_factor_webauthn(auth.ctx(), &token).await {
        Ok(started) => json_response(
            StatusCode::OK,
            json!({"token": started.token, "options": started.options}),
        ),
        Err(error) => failure(&error),
    }
}

#[derive(Deserialize)]
struct WebauthnBody {
    token: String,
    /// The browser's answer, as the client script serialized it.
    response: serde_json::Value,
    #[serde(default)]
    redirect_to: Option<String>,
}

async fn read_json(request: Request) -> Result<(http::request::Parts, WebauthnBody), Response> {
    let (parts, body) = request.into_parts();
    let bytes: Bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE.into_response())?;
    let body = serde_json::from_slice::<WebauthnBody>(&bytes)
        .map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
    Ok((parts, body))
}

/// `POST /user/login/second-factor/webauthn`.
pub(crate) async fn webauthn_answer(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, body) = match read_json(request).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    let Some(token) = pending_cookie(&auth, &parts.headers) else {
        return refused();
    };
    let previous = parts
        .extensions
        .get::<Resolved>()
        .and_then(|resolved| resolved.session_value.clone());
    let result = sessions::complete_second_factor(
        auth.ctx(),
        &token,
        SecondFactorAnswer::Webauthn {
            token: body.token,
            response: body.response.to_string(),
        },
        client(&parts),
        user_agent(&parts),
        previous.as_deref(),
    )
    .await;
    match result {
        Ok(signed) => signed_in_json(&auth, &signed, body.redirect_to.as_deref()),
        Err(error) => failure(&error),
    }
}

fn signed_in_json(auth: &AuthWeb, signed: &sessions::SignedIn, redirect_to: Option<&str>) -> Response {
    let mut response = json_response(StatusCode::OK, json!({"redirect": safe_redirect(redirect_to)}));
    set_session_cookies(auth, signed, &mut response);
    response
}

/// `POST /user/login/passkey/options`.
pub(crate) async fn passkey_options(State(auth): State<AuthWeb>) -> Response {
    match twofa::begin_passkey_sign_in(auth.ctx()).await {
        Ok(started) => json_response(
            StatusCode::OK,
            json!({"token": started.token, "options": started.options}),
        ),
        Err(error) => failure(&error),
    }
}

/// `POST /user/login/passkey`.
pub(crate) async fn passkey_sign_in(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, body) = match read_json(request).await {
        Ok(read) => read,
        Err(response) => return response,
    };
    let previous = parts
        .extensions
        .get::<Resolved>()
        .and_then(|resolved| resolved.session_value.clone());
    match sessions::sign_in_with_passkey(
        auth.ctx(),
        &body.token,
        &body.response.to_string(),
        client(&parts),
        user_agent(&parts),
        previous.as_deref(),
    )
    .await
    {
        Ok(signed) => signed_in_json(&auth, &signed, body.redirect_to.as_deref()),
        Err(error) => failure(&error),
    }
}
