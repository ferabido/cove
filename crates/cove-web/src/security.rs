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

/// The policy of a page that mounts the code editor: CodeMirror creates `<style>` elements, which carry
/// `nonce` (a fresh [`cove_core::random::csp_nonce`] of this response). Styles stay limited to the own origin
/// plus elements with that nonce; there is still no `unsafe-inline`.
pub fn content_security_policy_with_style_nonce(nonce: &str) -> String {
    content_security_policy().replace("style-src 'self';", &format!("style-src 'self' 'nonce-{nonce}';"))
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

/// The path prefix of user content (raw files, attachments, rendered HTML and SVG of repositories). With
/// `security.user_content_host` set, only that host serves it and that host serves nothing else.
pub const USER_CONTENT_PREFIX: &str = "/-/user-content/";

/// A response for content users wrote (E20.3): raw HTML, SVG, any file a browser could execute.
/// `Content-Security-Policy: sandbox` (no scripts, no same-origin access, no forms, no plug-ins) keeps it
/// from acting as the site even when someone opens it directly; `nosniff` keeps the browser from
/// guessing another type. `download` adds `Content-Disposition: attachment` (the browser saves the file
/// instead of showing it); the file name keeps only safe characters.
pub fn user_content_response(
    content_type: &str,
    file_name: Option<&str>,
    download: bool,
    body: impl Into<axum::body::Body>,
) -> Response {
    let mut response = Response::new(body.into());
    let h = response.headers_mut();
    let content_type =
        HeaderValue::from_str(content_type).unwrap_or(HeaderValue::from_static("application/octet-stream"));
    h.insert(header::CONTENT_TYPE, content_type);
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; img-src data:; sandbox"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=0, must-revalidate"),
    );
    let safe: String = file_name
        .unwrap_or("download")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    let safe = if safe.is_empty() {
        "download".to_owned()
    } else {
        safe
    };
    let kind = if download { "attachment" } else { "inline" };
    if let Ok(value) = HeaderValue::from_str(&format!("{kind}; filename=\"{safe}\"")) {
        h.insert(header::CONTENT_DISPOSITION, value);
    }
    response
}
