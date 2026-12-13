//! The OAuth 2.1 endpoints (E03.14) on Gitea's paths, over `cove_core::oauth`:
//!
//! | Path | |
//! |---|---|
//! | `GET /login/oauth/authorize` | the authorization request of a signed-in user; leads to the consent page |
//! | `POST /login/oauth/access_token` | the token endpoint (authorization code and refresh token grants) |
//! | `POST /login/oauth/revoke` | token revocation (RFC 7009) |
//! | `POST /login/oauth/register` | dynamic client registration (RFC 7591), while the instance allows it |
//! | `GET /.well-known/oauth-authorization-server` | the metadata (RFC 8414) |
//! | `GET /.well-known/openid-configuration` | the OpenID Connect discovery document (E04.4) |
//! | `GET /login/oauth/keys` | the public keys of ID tokens (JWKS) |
//! | `GET`, `POST /login/oauth/userinfo` | the claims of the user of a bearer token whose grant has `openid` |
//!
//! The authorization endpoint and the consent page sit behind the session layer (cookies, CSRF). The
//! token, revocation and metadata endpoints do not: they are called by programs, carry no cookies, and
//! authenticate by the client's credentials and the codes or tokens themselves. They answer with
//! `Cache-Control: no-store` and, since clients may run in a browser, allow cross-origin calls without
//! credentials.

use axum::body::to_bytes;
use axum::extract::{RawQuery, Request, State};
use axum::response::{IntoResponse, Redirect, Response};
use base64ct::{Base64, Encoding};
use cove_core::oauth::{
    self, AuthorizeFailure, AuthorizeRequest, ClientCredentials, DecisionOutcome, OAuthError, TokenRequest,
};
use cove_core::{Actor, Ctx, Error};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use serde_json::json;

use crate::consent::{BoxFuture, ConsentHandler, ConsentOutcome, ConsentRequest};
use crate::extract::SignedInUser;
use crate::renderer::AuthPage;
use crate::texts;
use crate::{AuthWeb, CONSENT_PATH, pages};

/// The largest body of the token and revocation endpoints.
const MAX_BODY_BYTES: usize = 16 * 1024;

/// The consent page of the built-in authorization server: the pending request is the one stored by
/// `cove_core::oauth::begin_authorization`.
pub(crate) struct OAuthConsent;

impl ConsentHandler for OAuthConsent {
    fn pending<'a>(
        &'a self,
        ctx: &'a Ctx,
        actor: &'a Actor,
        request: &'a str,
    ) -> BoxFuture<'a, Result<ConsentRequest, Error>> {
        Box::pin(async move {
            let pending = oauth::pending_authorization(ctx, actor, request).await?;
            Ok(ConsentRequest {
                client_name: pending.application_name,
                redirect_host: pending.redirect_host,
                scopes: pending
                    .identity_scopes
                    .names()
                    .into_iter()
                    .map(str::to_owned)
                    .chain(pending.scopes.to_vec().iter().map(ToString::to_string))
                    .collect(),
                repositories: pending.repositories.unwrap_or_default(),
            })
        })
    }

    fn decide<'a>(
        &'a self,
        ctx: &'a Ctx,
        actor: &'a Actor,
        request: &'a str,
        approved: bool,
    ) -> BoxFuture<'a, Result<ConsentOutcome, Error>> {
        Box::pin(async move {
            let decision = oauth::decide_authorization(ctx, actor, request, approved).await?;
            let issuer = oauth::issuer(&ctx.base_url());
            let mut params: Vec<(&str, &str)> = Vec::new();
            match &decision.outcome {
                DecisionOutcome::Approved(code) => params.push(("code", code.expose())),
                DecisionOutcome::Denied => {
                    params.push(("error", "access_denied"));
                    params.push(("error_description", "the user denied the request"));
                }
            }
            if let Some(state) = &decision.state {
                params.push(("state", state));
            }
            params.push(("iss", &issuer));
            Ok(ConsentOutcome::Redirect(redirect_with(
                &decision.redirect_uri,
                &params,
            )))
        })
    }
}

/// `uri` with `params` added to its query (RFC 6749 section 3.1.2: a registered URI may have one).
fn redirect_with(uri: &str, params: &[(&str, &str)]) -> String {
    let query = serde_urlencoded::to_string(params).unwrap_or_default();
    let separator = if uri.contains('?') { '&' } else { '?' };
    format!("{uri}{separator}{query}")
}

/// `GET /login/oauth/authorize`.
pub(crate) async fn authorize(
    State(auth): State<AuthWeb>,
    user: SignedInUser,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let t = texts::for_request(&headers);
    let invalid_page = || {
        pages::page(
            auth.renderer(),
            StatusCode::BAD_REQUEST,
            AuthPage::Message {
                texts: t,
                title: t.authorize_invalid_title,
                id: "authorize-error",
                text: t.authorize_invalid_text,
                error: true,
            },
            true,
        )
    };
    let Ok(pairs) = serde_urlencoded::from_str::<Vec<(String, String)>>(query.as_deref().unwrap_or_default())
    else {
        return invalid_page();
    };
    let Some(mut request) = authorize_request(pairs) else {
        // A parameter given twice (RFC 6749 section 3.1): nothing can be trusted, no redirect.
        return invalid_page();
    };
    request.auth_time = Some(user.session().created_at);
    match oauth::begin_authorization(auth.ctx(), user.actor(), request).await {
        Ok(id) => {
            let query = serde_urlencoded::to_string([("request", id)]).unwrap_or_default();
            Redirect::to(&format!("{CONSENT_PATH}?{query}")).into_response()
        }
        Err(AuthorizeFailure::Invalid(error)) => {
            if error.code == "server_error" {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            invalid_page()
        }
        Err(AuthorizeFailure::Redirect {
            redirect_uri,
            error,
            state,
        }) => {
            let issuer = oauth::issuer(&auth.ctx().base_url());
            let mut params = vec![("error", error.code), ("error_description", error.description)];
            if let Some(state) = &state {
                params.push(("state", state));
            }
            params.push(("iss", &issuer));
            Redirect::to(&redirect_with(&redirect_uri, &params)).into_response()
        }
    }
}

/// The authorization request of a query; `None` when a parameter occurs twice (`repository` may).
fn authorize_request(pairs: Vec<(String, String)>) -> Option<AuthorizeRequest> {
    let mut request = AuthorizeRequest::default();
    let mut seen: Vec<String> = Vec::new();
    for (name, value) in pairs {
        if name != "repository" {
            if seen.contains(&name) {
                return None;
            }
            seen.push(name.clone());
        }
        match name.as_str() {
            "client_id" => request.client_id = value,
            "redirect_uri" => request.redirect_uri = Some(value),
            "response_type" => request.response_type = Some(value),
            "scope" => request.scope = Some(value),
            "state" => request.state = Some(value),
            "code_challenge" => request.code_challenge = Some(value),
            "code_challenge_method" => request.code_challenge_method = Some(value),
            "resource" => request.resource = Some(value),
            "nonce" => request.nonce = Some(value),
            "repository" => request.repositories.push(value),
            _ => {}
        }
    }
    Some(request)
}

fn cors(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
}

fn no_store(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
}

fn json_response(status: StatusCode, body: serde_json::Value) -> Response {
    let mut response = (status, body.to_string()).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    no_store(&mut response);
    cors(&mut response);
    response
}

fn error_response(error: OAuthError, basic: bool) -> Response {
    let status = match error.code {
        "invalid_client" => StatusCode::UNAUTHORIZED,
        "access_denied" => StatusCode::FORBIDDEN,
        "temporarily_unavailable" => StatusCode::TOO_MANY_REQUESTS,
        "server_error" => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    };
    let mut response = json_response(
        status,
        json!({"error": error.code, "error_description": error.description}),
    );
    if error.code == "invalid_client" && basic {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"rgit-cove\", charset=\"UTF-8\""),
        );
    }
    response
}

/// Decodes a part of the `Authorization: Basic` credentials (RFC 6749 section 2.3.1: form-urlencoded).
fn form_decode(part: &str) -> String {
    url::form_urlencoded::parse(format!("={part}").as_bytes())
        .next()
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// The parsed body of a token or revocation request and the client's credentials.
struct ClientRequest {
    fields: Vec<(String, String)>,
    credentials: ClientCredentials,
    basic: bool,
}

impl ClientRequest {
    fn field(&self, name: &str) -> Option<String> {
        self.fields
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }
}

/// Reads the form body and the credentials: HTTP Basic or `client_id` and `client_secret` in the body, not
/// both, and no parameter twice.
async fn client_request(headers: &HeaderMap, body: axum::body::Body) -> Result<ClientRequest, Response> {
    let bad = |text: &'static str| error_response(OAuthError::invalid_request(text), false);
    let form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| {
            mime.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if !form {
        return Err(bad("the body must be application/x-www-form-urlencoded"));
    }
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE.into_response())?;
    let fields = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&bytes)
        .map_err(|_| bad("the body is not valid form data"))?;
    for (i, (name, _)) in fields.iter().enumerate() {
        if fields[..i].iter().any(|(other, _)| other == name) {
            return Err(bad("a parameter occurs more than once"));
        }
    }
    let body_id = fields
        .iter()
        .find(|(k, _)| k == "client_id")
        .map(|(_, v)| v.clone());
    let body_secret = fields
        .iter()
        .find(|(k, _)| k == "client_secret")
        .map(|(_, v)| v.clone());
    let mut credentials = ClientCredentials {
        client_id: body_id,
        client_secret: body_secret,
    };
    let mut basic = false;
    if let Some(value) = headers.get(header::AUTHORIZATION) {
        let value = value
            .to_str()
            .map_err(|_| bad("the Authorization header is malformed"))?;
        let Some((scheme, encoded)) = value.split_once(' ') else {
            return Err(bad("the Authorization header is malformed"));
        };
        if !scheme.eq_ignore_ascii_case("Basic") {
            return Err(bad("the Authorization header must use the Basic scheme"));
        }
        if credentials.client_secret.is_some() {
            return Err(bad("use one method to authenticate the client"));
        }
        let decoded = Base64::decode_vec(encoded.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(|| bad("the Authorization header is malformed"))?;
        let (id, secret) = decoded
            .split_once(':')
            .ok_or_else(|| bad("the Authorization header is malformed"))?;
        let id = form_decode(id);
        if credentials.client_id.as_ref().is_some_and(|body| *body != id) {
            return Err(bad("client_id differs from the one in the Authorization header"));
        }
        credentials = ClientCredentials {
            client_id: Some(id),
            client_secret: Some(form_decode(secret)),
        };
        basic = true;
    }
    Ok(ClientRequest {
        fields,
        credentials,
        basic,
    })
}

/// `POST /login/oauth/access_token`.
pub(crate) async fn token(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let client = match client_request(&parts.headers, body).await {
        Ok(client) => client,
        Err(response) => return response,
    };
    let token_request = TokenRequest {
        grant_type: client.field("grant_type").unwrap_or_default(),
        code: client.field("code"),
        redirect_uri: client.field("redirect_uri"),
        code_verifier: client.field("code_verifier"),
        refresh_token: client.field("refresh_token"),
        scope: client.field("scope"),
        resource: client.field("resource"),
        client: client.credentials,
    };
    match oauth::issue_tokens(auth.ctx(), token_request).await {
        Ok(issued) => {
            let mut body = json!({
                "access_token": issued.access_token.expose(),
                "token_type": "Bearer",
                "expires_in": issued.expires_in,
                "refresh_token": issued.refresh_token.expose(),
                "scope": issued.scope(),
            });
            if let (Some(id_token), Some(map)) = (&issued.id_token, body.as_object_mut()) {
                map.insert("id_token".into(), json!(id_token.expose()));
            }
            json_response(StatusCode::OK, body)
        }
        Err(error) => error_response(error, client.basic),
    }
}

/// `POST /login/oauth/revoke`.
pub(crate) async fn revoke(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let client = match client_request(&parts.headers, body).await {
        Ok(client) => client,
        Err(response) => return response,
    };
    let Some(token) = client.field("token") else {
        return error_response(OAuthError::invalid_request("token is required"), client.basic);
    };
    match oauth::revoke(auth.ctx(), client.credentials, &token).await {
        Ok(()) => {
            let mut response = StatusCode::OK.into_response();
            no_store(&mut response);
            cors(&mut response);
            response
        }
        Err(error) => error_response(error, client.basic),
    }
}

/// The JSON document at `path`, `Cache-Control: public` (it is the same for everybody), cross-origin
/// readable.
fn public_json(document: serde_json::Value, max_age: u32) -> Response {
    let mut response = (StatusCode::OK, document.to_string()).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!("public, max-age={max_age}")) {
        headers.insert(header::CACHE_CONTROL, value);
    }
    cors(&mut response);
    response
}

/// `GET /.well-known/openid-configuration` (and the form with the issuer's path appended).
pub(crate) async fn openid_configuration(State(auth): State<AuthWeb>, request: Request) -> Response {
    let base = auth.ctx().base_url();
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    // Both forms of RFC 8414 (the issuer's path inserted) are served; the document is the same.
    let issuer_path = oauth::metadata_path(&base).replacen(oauth::METADATA_PATH, "", 1);
    let expected = format!("{}{issuer_path}", oauth::oidc::OPENID_CONFIGURATION_PATH);
    if request.uri().path() != expected {
        return StatusCode::NOT_FOUND.into_response();
    }
    public_json(oauth::oidc::discovery_document_for(auth.ctx()), 300)
}

/// `GET /login/oauth/keys`: the public keys ID tokens are signed with.
pub(crate) async fn jwks(State(auth): State<AuthWeb>) -> Response {
    match oauth::oidc::published_jwks(auth.ctx()).await {
        // Clients cache the key set; a rotation keeps the old key published long past this.
        Ok(document) => public_json(document, 300),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `GET` and `POST /login/oauth/userinfo` (OpenID Connect Core section 5.3): the claims of the user the
/// access token (`Authorization: Bearer`) belongs to.
pub(crate) async fn userinfo(State(auth): State<AuthWeb>, headers: HeaderMap) -> Response {
    let bearer_error = |status: StatusCode, challenge: &'static str| {
        let mut response = status.into_response();
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static(challenge));
        no_store(&mut response);
        cors(&mut response);
        response
    };
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, token)| token.trim());
    let Some(token) = token else {
        return bearer_error(StatusCode::UNAUTHORIZED, "Bearer realm=\"rgit-cove\"");
    };
    match oauth::oidc::userinfo(auth.ctx(), token).await {
        Ok(claims) => json_response(StatusCode::OK, claims),
        Err(oauth::UserinfoError::InvalidToken) => bearer_error(
            StatusCode::UNAUTHORIZED,
            "Bearer realm=\"rgit-cove\", error=\"invalid_token\"",
        ),
        Err(oauth::UserinfoError::InsufficientScope) => bearer_error(
            StatusCode::FORBIDDEN,
            "Bearer realm=\"rgit-cove\", error=\"insufficient_scope\", scope=\"openid\"",
        ),
        Err(oauth::UserinfoError::Server) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// `POST /login/oauth/register` (RFC 7591): a JSON document with the client's metadata.
pub(crate) async fn register(State(auth): State<AuthWeb>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let bad = |text: &'static str| error_response(OAuthError::new("invalid_client_metadata", text), false);
    let json = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return bad("the body must be application/json");
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(document) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return bad("the body is not valid JSON");
    };
    let Some(document) = document.as_object() else {
        return bad("the body must be a JSON object");
    };
    // A member of the wrong type is a malformed document, not an absent one.
    let text = |name: &str| match document.get(name) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(()),
    };
    let list = |name: &str| match document.get(name) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or(()))
            .collect::<Result<Vec<_>, ()>>()
            .map(Some),
        Some(_) => Err(()),
    };
    let (Ok(client_name), Ok(method), Ok(uris), Ok(grants), Ok(responses)) = (
        text("client_name"),
        text("token_endpoint_auth_method"),
        list("redirect_uris"),
        list("grant_types"),
        list("response_types"),
    ) else {
        return bad("a member has the wrong type");
    };
    let source = parts
        .extensions
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|axum::extract::ConnectInfo(addr)| addr.ip());
    let registration = oauth::RegisterClient {
        redirect_uris: uris.unwrap_or_default(),
        client_name,
        token_endpoint_auth_method: method,
        grant_types: grants,
        response_types: responses,
        source,
    };
    match oauth::register_client(auth.ctx(), registration).await {
        Ok(client) => json_response(
            StatusCode::CREATED,
            json!({
                "client_id": client.client_id,
                "client_id_issued_at": client.client_id_issued_at,
                "client_name": client.client_name,
                "redirect_uris": client.redirect_uris,
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
            }),
        ),
        Err(error) => error_response(error, false),
    }
}

/// `OPTIONS` of the token and revocation endpoints: the CORS preflight of browser clients.
pub(crate) async fn preflight() -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    cors(&mut response);
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type, authorization"),
    );
    headers.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    response
}

/// `OPTIONS` of the userinfo endpoint: the CORS preflight of browser clients.
pub(crate) async fn userinfo_preflight() -> Response {
    let mut response = preflight().await;
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    response
}

/// `GET /.well-known/oauth-authorization-server` (and the form with the issuer's path appended).
pub(crate) async fn metadata(State(auth): State<AuthWeb>, request: Request) -> Response {
    let base = auth.ctx().base_url();
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if request.uri().path() != oauth::metadata_path(&base) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut response = (
        StatusCode::OK,
        oauth::authorization_server_metadata_for(auth.ctx()).to_string(),
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    cors(&mut response);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_keep_a_registered_query() {
        assert_eq!(
            redirect_with("https://a.example/cb", &[("code", "c"), ("state", "s t")]),
            "https://a.example/cb?code=c&state=s+t"
        );
        assert_eq!(
            redirect_with("https://a.example/cb?x=1", &[("code", "c")]),
            "https://a.example/cb?x=1&code=c"
        );
    }

    #[test]
    fn basic_credentials_are_form_decoded() {
        assert_eq!(form_decode("a%3Ab+c"), "a:b c");
    }

    #[test]
    fn a_parameter_twice_is_refused() {
        let pairs = |list: &[(&str, &str)]| {
            list.iter()
                .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
                .collect()
        };
        assert!(authorize_request(pairs(&[("client_id", "a"), ("client_id", "b")])).is_none());
        let request = authorize_request(pairs(&[("repository", "a/b"), ("repository", "c/d")])).unwrap();
        assert_eq!(request.repositories, ["a/b", "c/d"]);
    }
}
