//! The session layer: resolves the session cookie, keeps the CSRF seed and checks the CSRF token of every
//! unsafe request.

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use cove_core::client::client_address;
use cove_core::sessions::{self, Session};
use cove_core::twofa;
use cove_core::users::reverse_proxy::{self, ProxyRequest};
use cove_core::{Actor, Error};
use http::{HeaderValue, Method, StatusCode, header};

use crate::cookies;
use crate::pages;
use crate::{AuthWeb, SECURITY_SETTINGS_PATH, SIGN_IN_PATH, SIGN_OUT_PATH};

/// The form field with the CSRF token.
pub const CSRF_FIELD: &str = "_csrf";
/// The request header with the CSRF token.
pub const CSRF_HEADER: &str = "x-csrf-token";
/// The `name` of the `<meta>` element with the CSRF token, for scripts.
pub const CSRF_META: &str = "csrf-token";

/// The largest `application/x-www-form-urlencoded` body the layer reads to find the token.
const MAX_FORM_BYTES: usize = 2 * 1024 * 1024;

/// A handler's request to change the browser's session cookie: put it in the response's extensions
/// (`response.extensions_mut().insert(...)`). The layer sets or removes the cookie, so handlers need not
/// know the cookie's name or mode.
#[derive(Clone, Debug)]
pub enum SessionCookieUpdate {
    /// The session got a new value (rotation after a change of privileges): set it.
    NewValue(sessions::SessionSecret),
    /// The session ended (the user revoked the session they use): remove the cookie.
    Ended,
}

/// What the layer learned about a request; the extractors read it.
#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    pub(crate) actor: Actor,
    pub(crate) session: Option<Session>,
    /// The session value the browser presented and that resolved, for sign-out and rotation.
    pub(crate) session_value: Option<String>,
    /// The CSRF token for forms on this page.
    pub(crate) csrf: String,
}

/// Paths users without a second factor may use while the instance requires one.
fn two_factor_exempt(path: &str) -> bool {
    path == SECURITY_SETTINGS_PATH
        || path.starts_with(&format!("{SECURITY_SETTINGS_PATH}/"))
        || path == SIGN_OUT_PATH
        || path == SIGN_IN_PATH
        || path.starts_with(&format!("{SIGN_IN_PATH}/"))
}

/// Paths whose POST carries its own authority and no session: the one-click unsubscribe of notification
/// mails (RFC 8058) is sent by the mail client with a signed token in the URL, never from a page of ours.
fn csrf_exempt(path: &str) -> bool {
    path == "/unsubscribe"
}

fn safe(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    )
}

/// The middleware of [`AuthWeb::protect`].
pub(crate) async fn session_layer(State(auth): State<AuthWeb>, request: Request, next: Next) -> Response {
    let mode = auth.config().cookies;
    let (mut parts, body) = request.into_parts();
    let presented = cookies::get(&parts.headers, mode.session_cookie()).map(str::to_owned);

    let mut clear_session = false;
    let (mut actor, mut session, mut session_value) = match presented {
        Some(value) => match sessions::authenticate_session(auth.ctx(), &value).await {
            Ok(active) => (active.actor, Some(active.session), Some(value)),
            Err(Error::Unauthenticated) => {
                clear_session = true;
                (Actor::Anonymous, None, None)
            }
            Err(error) => {
                tracing::error!(%error, "could not resolve a session");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        },
        None => (Actor::Anonymous, None, None),
    };

    // A user the trusted reverse proxy vouches for is signed in (a session is started), unless the browser's
    // session is already that user's.
    let mut proxy_cookie = None;
    if let Some(proxy) = auth.reverse_proxy()
        && let Some(identity) = proxy.identify(&parts)
    {
        let mut request = ProxyRequest::new(client_address()).user_agent(
            parts
                .headers
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok()),
        );
        if let (Some(session), Some(value)) = (&session, &session_value) {
            request = request.session(session.user, value.clone());
        }
        match reverse_proxy::sign_in(auth.ctx(), &identity, proxy.options(), &request).await {
            Ok(None) => {}
            Ok(Some(signed)) => {
                proxy_cookie = Some(signed.secret.expose().to_owned());
                session_value = Some(signed.secret.expose().to_owned());
                session = Some(signed.session);
                actor = signed.actor;
                clear_session = false;
            }
            Err(Error::Forbidden) => {
                return (StatusCode::FORBIDDEN, "this account may not sign in\n").into_response();
            }
            Err(Error::Unauthenticated) => {}
            // The instance asks for the second factor of people the proxy vouches for (`two_factor_external`):
            // the browser answers it on the second-factor page; the pending sign-in is made once.
            Err(Error::Conflict { .. }) if !parts.uri.path().starts_with("/assets/") => {
                if parts.uri.path().starts_with(SIGN_IN_PATH) {
                    // The page and its answers are served to the visitor who is not yet signed in.
                } else {
                    let pending_cookie = cookies::get(&parts.headers, mode.second_factor_cookie());
                    let secret = match pending_cookie {
                        Some(_) => None,
                        None => match reverse_proxy::pending_second_factor(
                            auth.ctx(),
                            &identity,
                            client_address(),
                        )
                        .await
                        {
                            Ok(pending) => Some(pending.secret.expose().to_owned()),
                            Err(_) => return StatusCode::FORBIDDEN.into_response(),
                        },
                    };
                    let query = serde_urlencoded::to_string([(
                        crate::REDIRECT_PARAMETER,
                        parts.uri.path_and_query().map_or("/", |p| p.as_str()),
                    )])
                    .unwrap_or_default();
                    let mut response =
                        Redirect::to(&format!("{}?{query}", crate::SECOND_FACTOR_PATH)).into_response();
                    if let Some(secret) = secret {
                        append_cookie(
                            &mut response,
                            mode.set_cookie(
                                mode.second_factor_cookie(),
                                &secret,
                                Some(cove_core::twofa::CHALLENGE_LIFETIME),
                            ),
                        );
                    }
                    return response;
                }
            }
            Err(error) => {
                tracing::error!(%error, "reverse-proxy sign-in failed");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }

    // The value the CSRF token is bound to: the session, else the seed cookie, else a new seed.
    let mut new_seed = None;
    let binding = match &session_value {
        Some(value) => value.clone(),
        None => match cookies::get(&parts.headers, mode.seed_cookie())
            .filter(|seed| sessions::csrf_token(seed).is_some())
        {
            Some(seed) => seed.to_owned(),
            None => match sessions::new_csrf_seed() {
                Ok(seed) => {
                    let value = seed.expose().to_owned();
                    new_seed = Some(value.clone());
                    value
                }
                Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            },
        },
    };
    let Some(csrf) = sessions::csrf_token(&binding) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };

    let mut body = body;
    if !safe(&parts.method) && !csrf_exempt(parts.uri.path()) {
        let cross_site = parts
            .headers
            .get("sec-fetch-site")
            .is_some_and(|site| site.as_bytes().eq_ignore_ascii_case(b"cross-site"));
        let (token, rebuilt) = match presented_token(&parts, body).await {
            Ok(found) => found,
            Err(response) => return response,
        };
        body = rebuilt;
        let valid = token.is_some_and(|token| sessions::csrf_valid(&binding, &token));
        if cross_site || !valid {
            tracing::info!(method = %parts.method, path = %parts.uri.path(), "request refused: CSRF check failed");
            let mut response = pages::csrf_failed(&auth, &parts.headers);
            if let Some(seed) = &new_seed {
                append_cookie(&mut response, mode.set_cookie(mode.seed_cookie(), seed, None));
            }
            return response;
        }
    }

    // The instance requires a second factor and this user has none: only the security settings (where they
    // set one up) and sign-out are open to them.
    if let Actor::User(user) = &actor
        && !two_factor_exempt(parts.uri.path())
    {
        match twofa::enrolment_required(
            auth.ctx(),
            user.id(),
            session.as_ref().map(|s| s.sign_in_kind).unwrap_or_default(),
        )
        .await
        {
            Ok(false) => {}
            Ok(true) => {
                if matches!(parts.method, Method::GET | Method::HEAD) {
                    return Redirect::to(&format!("{SECURITY_SETTINGS_PATH}?required=1")).into_response();
                }
                return pages::two_factor_required(&auth, &parts.headers);
            }
            Err(error) => {
                tracing::error!(%error, "could not check the two-factor policy");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }

    parts.extensions.insert(Resolved {
        actor,
        session,
        session_value,
        csrf,
    });
    let mut response = next.run(Request::from_parts(parts, body)).await;
    if let Some(value) = proxy_cookie
        && response.extensions().get::<SessionCookieUpdate>().is_none()
    {
        append_cookie(
            &mut response,
            mode.set_cookie(mode.session_cookie(), &value, Some(sessions::SESSION_LIFETIME)),
        );
    }
    let sets = |response: &Response, name: &str| {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| value.as_bytes().starts_with(format!("{name}=").as_bytes()))
    };
    match response.extensions_mut().remove::<SessionCookieUpdate>() {
        Some(SessionCookieUpdate::NewValue(secret)) => {
            append_cookie(
                &mut response,
                mode.set_cookie(
                    mode.session_cookie(),
                    secret.expose(),
                    Some(sessions::SESSION_LIFETIME),
                ),
            );
            clear_session = false;
        }
        Some(SessionCookieUpdate::Ended) => {
            append_cookie(&mut response, mode.delete_cookie(mode.session_cookie()));
            clear_session = false;
        }
        None => {}
    }
    if let Some(seed) = new_seed
        && !sets(&response, mode.seed_cookie())
        && !sets(&response, mode.session_cookie())
    {
        append_cookie(&mut response, mode.set_cookie(mode.seed_cookie(), &seed, None));
    }
    if clear_session && !sets(&response, mode.session_cookie()) {
        append_cookie(&mut response, mode.delete_cookie(mode.session_cookie()));
    }
    response
}

pub(crate) fn append_cookie(response: &mut Response, value: HeaderValue) {
    response.headers_mut().append(header::SET_COOKIE, value);
}

/// The token a request presents (header, query parameter, or form field of a URL-encoded body) and the
/// body to pass on (the same bytes when it was read).
async fn presented_token(
    parts: &http::request::Parts,
    body: Body,
) -> Result<(Option<String>, Body), Response> {
    if let Some(value) = parts.headers.get(CSRF_HEADER) {
        return Ok((value.to_str().ok().map(str::to_owned), body));
    }
    if let Some(query) = parts.uri.query()
        && let Some(token) = field(query.as_bytes())
    {
        return Ok((Some(token), body));
    }
    let urlencoded = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| {
            mime.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if !urlencoded {
        return Ok((None, body));
    }
    let bytes = to_bytes(body, MAX_FORM_BYTES)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE.into_response())?;
    let token = field(&bytes);
    Ok((token, Body::from(bytes)))
}

/// The value of the field [`CSRF_FIELD`] of a URL-encoded text.
fn field(encoded: &[u8]) -> Option<String> {
    serde_urlencoded::from_bytes::<Vec<(String, String)>>(encoded)
        .ok()?
        .into_iter()
        .find(|(name, _)| name == CSRF_FIELD)
        .map(|(_, value)| value)
}
