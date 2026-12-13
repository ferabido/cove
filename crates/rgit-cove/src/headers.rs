//! Security headers of every response and the host split for user content (E20.3).
//!
//! The web UI sets its own content security policy ([`cove_web::security`]); this layer covers the rest
//! (API, MCP, OAuth endpoints, git, errors, the guard's 429): `X-Content-Type-Options: nosniff`,
//! `Referrer-Policy`, `Cross-Origin-Opener-Policy` and `Cross-Origin-Resource-Policy`, a restrictive
//! policy for responses that are not pages (`default-src 'none'; frame-ancestors 'none'`), and
//! `Strict-Transport-Security` when `base_url` is `https://` (settings `security.hsts_*`). A header
//! a handler set itself stays. `Cross-Origin-Embedder-Policy` is not sent: it would break the pages
//! that embed other origins' images for no gain here.
//!
//! With `security.user_content_host` set, a request for that host reaches only
//! [`cove_web::security::USER_CONTENT_PREFIX`] (and `/healthz`) and carries no `Cookie` or
//! `Authorization` header into the handler, so content users wrote never runs with the session's
//! origin; the main host refuses that prefix.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use cove_web::security::USER_CONTENT_PREFIX;

use crate::config::Settings;

/// The prepared headers and the user content host.
#[derive(Debug)]
pub struct SecurityHeaders {
    hsts: Option<HeaderValue>,
    user_content_host: Option<String>,
}

impl SecurityHeaders {
    /// Prepares the headers from the settings.
    pub fn new(settings: &Settings) -> Self {
        let security = &settings.security;
        let https = settings
            .base_url
            .as_deref()
            .is_some_and(|url| url.trim_start().to_ascii_lowercase().starts_with("https://"));
        let hsts = (https && security.hsts_max_age_secs > 0)
            .then(|| {
                let mut value = format!("max-age={}", security.hsts_max_age_secs);
                if security.hsts_include_subdomains {
                    value.push_str("; includeSubDomains");
                }
                if security.hsts_preload {
                    value.push_str("; preload");
                }
                HeaderValue::from_str(&value).ok()
            })
            .flatten();
        let user_content_host = security
            .user_content_host
            .as_deref()
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty());
        Self {
            hsts,
            user_content_host,
        }
    }

    /// The `Strict-Transport-Security` value, when it is sent.
    pub fn hsts(&self) -> Option<&HeaderValue> {
        self.hsts.as_ref()
    }
}

/// The host of a request without the port, in lower case.
fn request_host(request: &Request) -> Option<String> {
    let raw = request
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))?;
    let host = match raw.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => raw.split(':').next().unwrap_or(raw),
    };
    Some(host.to_ascii_lowercase())
}

/// The layer (an axum middleware).
pub async fn layer(
    State(headers): State<Arc<SecurityHeaders>>,
    mut request: Request,
    next: Next,
) -> Response {
    let on_content_host = match (&headers.user_content_host, request_host(&request)) {
        (Some(content), Some(host)) => &host == content,
        _ => false,
    };
    let is_content_path = request.uri().path().starts_with(USER_CONTENT_PREFIX);
    let refused = if on_content_host {
        !is_content_path && request.uri().path() != "/healthz"
    } else {
        is_content_path && headers.user_content_host.is_some()
    };
    let mut response = if refused {
        StatusCode::NOT_FOUND.into_response()
    } else {
        if on_content_host {
            // No session and no token reach content users wrote.
            request.headers_mut().remove(header::COOKIE);
            request.headers_mut().remove(header::AUTHORIZATION);
        }
        next.run(request).await
    };
    let h = response.headers_mut();
    let mut set = |name: HeaderName, value: HeaderValue| {
        h.entry(name).or_insert(value);
    };
    set(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    set(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    set(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    set(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    set(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    );
    if let Some(hsts) = &headers.hsts {
        set(header::STRICT_TRANSPORT_SECURITY, hsts.clone());
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;

    fn app(host: Option<&str>) -> Router {
        let mut settings = Settings {
            base_url: Some("https://git.example.org".into()),
            ..Settings::default()
        };
        settings.security.user_content_host = host.map(str::to_owned);
        let headers = Arc::new(SecurityHeaders::new(&settings));
        Router::new()
            .route(
                "/-/user-content/{*file}",
                get(|request: Request| async move {
                    let seen = request.headers().contains_key(header::COOKIE)
                        || request.headers().contains_key(header::AUTHORIZATION);
                    cove_web::security::user_content_response(
                        "image/svg+xml",
                        Some("a b<c>.svg"),
                        false,
                        if seen { "credentials" } else { "clean" },
                    )
                }),
            )
            .route("/page", get(|| async { "page" }))
            .layer(axum::middleware::from_fn_with_state(headers, layer))
    }

    async fn get_with(app: Router, host: &str, path: &str) -> (StatusCode, Response) {
        let request = Request::builder()
            .uri(path)
            .header(header::HOST, host)
            .header(header::COOKIE, "session=secret")
            .header(header::AUTHORIZATION, "Bearer secret")
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        (response.status(), response)
    }

    #[tokio::test]
    async fn the_content_host_serves_only_user_content_without_credentials() {
        let app = || app(Some("Usercontent.Example.org"));
        let (status, response) =
            get_with(app(), "usercontent.example.org:8443", "/-/user-content/x.svg").await;
        assert_eq!(status, StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 100).await.unwrap();
        assert_eq!(&body[..], b"clean");
        let (status, _) = get_with(app(), "usercontent.example.org", "/page").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // The main host does not serve it once a content host exists.
        let (status, _) = get_with(app(), "git.example.org", "/-/user-content/x.svg").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = get_with(app(), "git.example.org", "/page").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn without_a_content_host_user_content_is_sandboxed_on_the_main_host() {
        let (status, response) = get_with(app(None), "git.example.org", "/-/user-content/x.svg").await;
        assert_eq!(status, StatusCode::OK);
        let h = response.headers();
        assert!(
            h[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("sandbox")
        );
        assert_eq!(h[header::CONTENT_DISPOSITION], "inline; filename=\"a_b_c_.svg\"");
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(h.contains_key(header::STRICT_TRANSPORT_SECURITY));
    }
}
