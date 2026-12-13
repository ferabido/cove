//! Security headers of every web response (docs/concept/08-security.md, ADR 0005).
//!
//! The content security policy allows scripts and styles from the own origin only, plus the inline import
//! map by its hash: no inline script, no inline style, no `eval`. A response that already carries one of
//! these headers keeps its own (a page with special needs sets its policy itself).

use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, header};
use axum::middleware::Next;
use axum::response::Response;
use std::sync::OnceLock;

use crate::assets;

/// The content security policy of the web UI.
pub fn content_security_policy() -> &'static str {
    static POLICY: OnceLock<String> = OnceLock::new();
    POLICY.get_or_init(|| {
        format!(
            "default-src 'none'; script-src 'self' '{}'; style-src 'self'; img-src 'self'; \
             font-src 'self'; connect-src 'self'; manifest-src 'self'; form-action 'self'; \
             base-uri 'none'; frame-ancestors 'none'; object-src 'none'",
            assets::import_map_csp_hash()
        )
    })
}

/// The policy for a page whose form may lead to another origin (`form_action_self` false: the consent
/// decision redirects to the client): the same without `form-action`.
pub fn content_security_policy_for(form_action_self: bool) -> String {
    let policy = content_security_policy();
    if form_action_self {
        policy.to_owned()
    } else {
        policy.replace(" form-action 'self';", "")
    }
}

/// Adds the headers (an axum middleware for the web router).
pub(crate) async fn headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let h = response.headers_mut();
    let mut set = |name: HeaderName, value: HeaderValue| {
        h.entry(name).or_insert(value);
    };
    if let Ok(csp) = HeaderValue::from_str(content_security_policy()) {
        set(header::CONTENT_SECURITY_POLICY, csp);
    }
    set(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    set(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    set(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    set(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    set(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    response
}
