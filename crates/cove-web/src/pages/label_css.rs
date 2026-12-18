//! Label colours without inline styles: the content security policy forbids `style` attributes, so a page
//! that shows labels links `/-/labels.css?c=<hex>&c=<hex>`, a small stylesheet with one class per colour
//! (`lc-<hex>` sets `--c`; the label chip derives tint, border and dot from it and keeps the text colour of the theme). The colours are validated
//! as `rrggbb`; the response is immutable, since the same URL always gives the same file. Served outside
//! the session layer like the avatars.

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cove_core::Ctx;

/// The most colours one stylesheet serves.
const MAX_COLOURS: usize = 100;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/-/labels.css", get(serve))
}

/// `rrggbb` of a stored colour (`#rrggbb`); `None` when it is not one.
pub(crate) fn hex(color: &str) -> Option<String> {
    let digits = color.strip_prefix('#').unwrap_or(color);
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then(|| digits.to_ascii_lowercase())
}

/// The CSS class of a colour.
pub(crate) fn class(color: &str) -> String {
    format!("lc-{}", hex(color).unwrap_or_else(|| "888888".to_owned()))
}

/// The stylesheet link for the colours of a page: sorted, without duplicates; `None` without colours.
pub(crate) fn stylesheet<'a>(colors: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut all: Vec<String> = colors.into_iter().filter_map(hex).collect();
    all.sort();
    all.dedup();
    all.truncate(MAX_COLOURS);
    if all.is_empty() {
        return None;
    }
    let query: Vec<String> = all.iter().map(|c| format!("c={c}")).collect();
    Some(format!("/-/labels.css?{}", query.join("&")))
}

async fn serve(uri: axum::http::Uri) -> Response {
    let pairs: Vec<(String, String)> =
        serde_urlencoded::from_str(uri.query().unwrap_or("")).unwrap_or_default();
    let mut css = String::new();
    for (key, value) in pairs.iter().take(MAX_COLOURS) {
        if key != "c" {
            continue;
        }
        let Some(hex) = hex(value) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        css.push_str(&format!(".lc-{hex}{{--c:#{hex}}}\n"));
    }
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        css,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_validated() {
        assert_eq!(hex("#A1b2C3").as_deref(), Some("a1b2c3"));
        assert_eq!(hex("#abc"), None);
        assert_eq!(hex("zzzzzz"), None);
        assert_eq!(
            stylesheet(["#ff0000", "#FF0000", "bad"]).unwrap(),
            "/-/labels.css?c=ff0000"
        );
        assert!(stylesheet([]).is_none());
    }
}
