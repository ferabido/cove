//! Label colours without inline styles: the content security policy forbids `style` attributes, so a page
//! that shows labels links `/-/labels.css?c=<hex>&c=<hex>`, a small stylesheet with one class per colour
//! (`lc-<hex>`: background, and a text colour that keeps the contrast readable). The colours are validated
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

fn channel(value: u8) -> f64 {
    let c = f64::from(value) / 255.0;
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// The text colour with the better contrast on `rrggbb` (WCAG relative luminance): black or white.
pub(crate) fn text_colour(hex: &str) -> &'static str {
    let value = u32::from_str_radix(hex, 16).unwrap_or(0x88_88_88);
    let (r, g, b) = ((value >> 16) as u8, (value >> 8) as u8, value as u8);
    let luminance = 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
    // Contrast against white is 1.05 / (L + 0.05), against black (L + 0.05) / 0.05.
    if (luminance + 0.05) / 0.05 >= 1.05 / (luminance + 0.05) {
        "#000000"
    } else {
        "#ffffff"
    }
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
        css.push_str(&format!(
            ".lc-{hex}{{background:#{hex};border-color:#{hex};color:{}}}\n",
            text_colour(&hex)
        ));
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
    fn text_colour_keeps_the_contrast() {
        assert_eq!(text_colour("000000"), "#ffffff");
        assert_eq!(text_colour("ffffff"), "#000000");
        assert_eq!(text_colour("ffff00"), "#000000");
        assert_eq!(text_colour("0000ff"), "#ffffff");
    }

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
