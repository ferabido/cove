//! HTML assertions by CSS selector, on top of `scraper`.
//!
//! ```
//! use cove_test::Page;
//! let page = Page::parse(r#"<ul class="repos"><li><a href="/a">alpha</a></li><li>beta</li></ul>"#);
//! page.assert_exists("ul.repos")
//!     .assert_count("ul.repos > li", 2)
//!     .assert_text("li a", "alpha")
//!     .assert_missing(".error");
//! assert_eq!(page.attr("li a", "href").as_deref(), Some("/a"));
//! assert_eq!(page.texts("li"), ["alpha", "beta"]);
//! ```
//!
//! Failures name the selector and show a snippet of the page. Texts are whitespace-normalized: runs of
//! whitespace become one space, and the ends are trimmed.
//!
//! A `Page` is not `Send` (the parsed tree uses non-atomic reference counts); parse it where it is used.

use scraper::{ElementRef, Html, Selector};

/// Characters of the page shown in a failure message.
const SNIPPET_CHARS: usize = 1500;

/// A parsed HTML document.
pub struct Page {
    source: String,
    html: Html,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("source", &snippet(&self.source))
            .finish()
    }
}

impl Page {
    /// Parses a whole document (fragments are fine too: the parser adds `html`, `head` and `body`).
    pub fn parse(source: &str) -> Page {
        Page {
            source: source.to_owned(),
            html: Html::parse_document(source),
        }
    }

    /// The HTML as it was received.
    pub fn source(&self) -> &str {
        &self.source
    }

    fn select<'a>(&'a self, selector: &str) -> Vec<ElementRef<'a>> {
        let parsed = parse_selector(selector);
        self.html.select(&parsed).collect()
    }

    /// The number of elements that match `selector`.
    #[track_caller]
    pub fn count(&self, selector: &str) -> usize {
        self.select(selector).len()
    }

    /// Whether any element matches `selector`.
    #[track_caller]
    pub fn exists(&self, selector: &str) -> bool {
        self.count(selector) > 0
    }

    /// The normalized text of the first element that matches `selector`; panics when none does.
    #[track_caller]
    pub fn text(&self, selector: &str) -> String {
        match self.select(selector).first() {
            Some(element) => element_text(element),
            None => self.fail(&format!("no element matches `{selector}`")),
        }
    }

    /// The normalized texts of every element that matches `selector`, in document order.
    #[track_caller]
    pub fn texts(&self, selector: &str) -> Vec<String> {
        self.select(selector).iter().map(element_text).collect()
    }

    /// The attribute `name` of the first element that matches `selector`, if both exist.
    #[track_caller]
    pub fn attr(&self, selector: &str, name: &str) -> Option<String> {
        self.select(selector)
            .first()
            .and_then(|e| e.value().attr(name))
            .map(str::to_owned)
    }

    /// The outer HTML of every element that matches `selector`.
    #[track_caller]
    pub fn html(&self, selector: &str) -> Vec<String> {
        self.select(selector).iter().map(ElementRef::html).collect()
    }

    /// Panics unless an element matches `selector`.
    #[track_caller]
    pub fn assert_exists(&self, selector: &str) -> &Self {
        if !self.exists(selector) {
            self.fail(&format!("no element matches `{selector}`"));
        }
        self
    }

    /// Panics if an element matches `selector`.
    #[track_caller]
    pub fn assert_missing(&self, selector: &str) -> &Self {
        let found = self.html(selector);
        if let Some(first) = found.first() {
            self.fail(&format!(
                "`{selector}` should match nothing but matches {} element(s), the first: {}",
                found.len(),
                snippet(first)
            ));
        }
        self
    }

    /// Panics unless exactly `expected` elements match `selector`.
    #[track_caller]
    pub fn assert_count(&self, selector: &str, expected: usize) -> &Self {
        let count = self.count(selector);
        if count != expected {
            self.fail(&format!(
                "`{selector}` matches {count} element(s), expected {expected}"
            ));
        }
        self
    }

    /// Panics unless the text of the first element matching `selector` contains `expected`.
    #[track_caller]
    pub fn assert_text(&self, selector: &str, expected: &str) -> &Self {
        let text = self.text(selector);
        if !text.contains(expected) {
            self.fail(&format!(
                "the text of `{selector}` is {text:?}, which does not contain {expected:?}"
            ));
        }
        self
    }

    #[track_caller]
    fn fail(&self, message: &str) -> ! {
        panic!("{message}\npage:\n{}", snippet(&self.source))
    }
}

#[track_caller]
fn parse_selector(selector: &str) -> Selector {
    Selector::parse(selector).unwrap_or_else(|e| panic!("invalid CSS selector `{selector}`: {e}"))
}

fn element_text(element: &ElementRef<'_>) -> String {
    let joined: String = element.text().collect();
    joined.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The start of `text`, cut at a character boundary.
fn snippet(text: &str) -> String {
    match text.char_indices().nth(SNIPPET_CHARS) {
        Some((cut, _)) => format!("{}\n[... {} more bytes]", &text[..cut], text.len() - cut),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html>
<html><head><title>Repos</title></head>
<body>
  <h1>  Your
     repositories </h1>
  <ul id="list">
    <li class="repo"><a href="/alice/one">one</a></li>
    <li class="repo private"><a href="/alice/two">two</a></li>
  </ul>
</body></html>"#;

    #[test]
    fn selectors_count_and_texts() {
        let page = Page::parse(PAGE);
        page.assert_exists("#list")
            .assert_count("li.repo", 2)
            .assert_count("li.private", 1)
            .assert_missing(".error")
            .assert_text("h1", "repositories");
        assert_eq!(page.text("h1"), "Your repositories");
        assert_eq!(page.texts("li.repo a"), ["one", "two"]);
        assert_eq!(page.attr("li.private a", "href").as_deref(), Some("/alice/two"));
        assert_eq!(page.attr("li.private a", "title"), None);
        assert_eq!(page.text("title"), "Repos");
    }

    fn panic_message(f: impl FnOnce() + std::panic::UnwindSafe) -> String {
        let payload = std::panic::catch_unwind(f).expect_err("should panic");
        payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_default()
    }

    #[test]
    fn failures_name_the_selector_and_show_the_page() {
        let message = panic_message(|| {
            Page::parse(PAGE).assert_exists("li.archived");
        });
        assert!(message.contains("no element matches `li.archived`"), "{message}");
        assert!(message.contains("<ul id=\"list\">"), "{message}");

        let message = panic_message(|| {
            Page::parse(PAGE).assert_count("li", 3);
        });
        assert!(
            message.contains("`li` matches 2 element(s), expected 3"),
            "{message}"
        );

        let message = panic_message(|| {
            Page::parse(PAGE).assert_missing("li.private");
        });
        assert!(message.contains("href=\"/alice/two\""), "{message}");

        let message = panic_message(|| {
            Page::parse(PAGE).count("li[");
        });
        assert!(message.contains("invalid CSS selector `li[`"), "{message}");
    }

    #[test]
    fn long_pages_are_cut_in_messages() {
        let long = "é".repeat(SNIPPET_CHARS + 10);
        let cut = snippet(&long);
        assert!(cut.starts_with(&"é".repeat(SNIPPET_CHARS)));
        assert!(cut.ends_with("[... 20 more bytes]"), "{cut}");
    }
}
