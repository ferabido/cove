//! The CSRF convention of the web UI, from the client's side.
//!
//! The session layer of `cove-auth-web` (E03.16) implements it for the built-in sign-in pages and the web
//! UI, so the harness can drive their forms:
//!
//! - Every page with a form that changes state carries the token as a hidden input named
//!   [`FIELD`] (`<input type="hidden" name="_csrf" value="...">`) inside the form, and pages that send
//!   requests from scripts carry it as `<meta name="csrf-token" content="...">` ([`META_NAME`]).
//! - A state-changing request is accepted when it sends the token as the form field [`FIELD`] or as the
//!   header [`HEADER`]. The harness sends both.
//!
//! [`token`] reads it from a page; [`TestClient::post_form_csrf`](crate::TestClient::post_form_csrf) and
//! [`TestClient::submit_form`](crate::TestClient::submit_form) send it.

use crate::html::Page;

/// Name of the form field that carries the token.
pub const FIELD: &str = "_csrf";
/// Name of the request header that carries the token.
pub const HEADER: &str = "x-csrf-token";
/// `name` of the `<meta>` element that carries the token.
pub const META_NAME: &str = "csrf-token";

/// The token of `page`: the value of the first hidden input named [`FIELD`], else the content of
/// `<meta name="csrf-token">`. `None` when neither exists or the value is empty.
pub fn token(page: &Page) -> Option<String> {
    let input = format!("input[name=\"{FIELD}\"]");
    let meta = format!("meta[name=\"{META_NAME}\"]");
    page.attr(&input, "value")
        .filter(|v| !v.is_empty())
        .or_else(|| page.attr(&meta, "content").filter(|v| !v.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_from_a_hidden_form_field() {
        let page = Page::parse(
            r#"<form method="post" action="/repo/new">
                 <input type="hidden" name="_csrf" value="tok-form">
                 <input name="name"></form>"#,
        );
        assert_eq!(token(&page).as_deref(), Some("tok-form"));
    }

    #[test]
    fn token_from_the_meta_element() {
        let page = Page::parse(
            r#"<html><head><meta name="csrf-token" content="tok-meta"></head><body></body></html>"#,
        );
        assert_eq!(token(&page).as_deref(), Some("tok-meta"));
    }

    #[test]
    fn the_form_field_wins_over_the_meta_element() {
        let page = Page::parse(
            r#"<head><meta name="csrf-token" content="tok-meta"></head>
               <body><form><input type="hidden" name="_csrf" value="tok-form"></form></body>"#,
        );
        assert_eq!(token(&page).as_deref(), Some("tok-form"));
    }

    #[test]
    fn no_or_empty_token() {
        assert_eq!(token(&Page::parse("<p>no form</p>")), None);
        assert_eq!(
            token(&Page::parse(r#"<input type="hidden" name="_csrf" value="">"#)),
            None
        );
        assert_eq!(
            token(&Page::parse(r#"<input type="hidden" name="csrf" value="x">"#)),
            None
        );
    }
}
