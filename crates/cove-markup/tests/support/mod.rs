//! What every rendered output must satisfy, shared by the Markdown tests and the fuzz targets.

use scraper::Html;

/// Elements that must never survive.
pub const FORBIDDEN_ELEMENTS: &[&str] = &[
    "script",
    "iframe",
    "frame",
    "frameset",
    "object",
    "embed",
    "applet",
    "style",
    "link",
    "meta",
    "base",
    "svg",
    "math",
    "form",
    "button",
    "textarea",
    "select",
    "option",
    "template",
    "noscript",
    "audio",
    "video",
    "source",
    "canvas",
    "xmp",
    "plaintext",
    "title",
    "head",
];

/// Whether a browser would treat the URL as http(s), mailto or a relative reference. Mirrors the URL
/// parser: tabs, newlines and leading control characters and spaces are removed first, and a scheme is
/// only what precedes the first colon when it consists of scheme characters alone.
pub fn url_is_harmless(url: &str) -> bool {
    let cleaned: String = url
        .trim_start_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect::<String>()
        .to_ascii_lowercase();
    match cleaned.split_once(':') {
        Some((scheme, _))
            if !scheme.is_empty()
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')) =>
        {
            matches!(scheme, "http" | "https" | "mailto")
        }
        _ => true,
    }
}

/// The whole safety contract of the output, checked structurally on the parsed HTML (so it holds however
/// the text is written).
pub fn assert_harmless(html: &str, what: &str) {
    let lower_html = html.to_ascii_lowercase();
    assert!(
        !lower_html.contains("<body") && !lower_html.contains("<html"),
        "{what}: {html}"
    );
    let dom = Html::parse_fragment(html);
    for node in dom.tree.nodes() {
        let Some(element) = node.value().as_element() else {
            continue;
        };
        let name = element.name();
        assert!(!FORBIDDEN_ELEMENTS.contains(&name), "{what}: <{name}> in {html}");
        for (attribute, value) in element.attrs() {
            assert!(!attribute.starts_with("on"), "{what}: {attribute}= in {html}");
            for banned in [
                "style",
                "srcdoc",
                "formaction",
                "action",
                "target",
                "xlink:href",
                "srcset",
                "background",
                "poster",
                "ping",
            ] {
                assert_ne!(attribute, banned, "{what}: {attribute}= in {html}");
            }
            let scheme_check = value.trim_start_matches(|c: char| c <= ' ').to_ascii_lowercase();
            for banned in ["javascript:", "vbscript:", "data:", "file:"] {
                assert!(
                    !scheme_check.starts_with(banned),
                    "{what}: {attribute}={value:?} in {html}"
                );
            }
            if matches!(attribute, "href" | "src") {
                assert!(url_is_harmless(value), "{what}: {attribute}={value:?} in {html}");
            }
            if attribute == "id" {
                assert!(
                    value.starts_with("user-content-"),
                    "{what}: id={value:?} in {html}"
                );
            }
            if attribute == "class" {
                for class in value.split_whitespace() {
                    assert!(
                        class.starts_with("hl-")
                            || class.starts_with("md-toc-level-")
                            || class.starts_with("language-")
                            || class.starts_with("markdown-alert")
                            || matches!(
                                class,
                                "anchor"
                                    | "footnote-ref"
                                    | "footnote-backref"
                                    | "footnotes"
                                    | "task-list-item"
                                    | "contains-task-list"
                                    | "md-plain"
                                    | "md-toc"
                                    | "emoji"
                            ),
                        "{what}: class {class:?} in {html}"
                    );
                }
            }
            if element.name() == "input" && attribute == "type" {
                assert_eq!(value, "checkbox", "{what}: {html}");
            }
        }
        if name == "a"
            && let Some(rel) = element.attr("rel")
        {
            assert!(rel.contains("noopener"), "{what}: rel={rel:?}");
        }
    }
    // Raw `javascript:` and its kin are caught in attribute values above (`url_is_harmless` for href and
    // src); a scheme in the escaped text of the document is just text.
}
