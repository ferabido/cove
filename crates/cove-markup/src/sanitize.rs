//! The allow-list sanitizer: everything that comes out of comrak, and the raw HTML a document carries,
//! passes through here before it is shown.

use std::borrow::Cow;
use std::collections::HashSet;

use ammonia::{Builder, UrlRelative};

use crate::links::{RepoLinks, Target};

/// Prefix of every `id` and of every `#fragment` link (as GitHub does), so that a document cannot take
/// over the ids of the page around it.
pub(crate) const ID_PREFIX: &str = "user-content-";

/// Class names a document may use: the ones the renderer itself writes, styled by `markdown.css` and
/// `highlight.css`. Any other class is dropped, so a document cannot borrow the classes of the page.
const CLASSES: &[&str] = &[
    "anchor",
    "footnote-ref",
    "footnote-backref",
    "footnotes",
    "markdown-alert",
    "markdown-alert-note",
    "markdown-alert-tip",
    "markdown-alert-important",
    "markdown-alert-warning",
    "markdown-alert-caution",
    "markdown-alert-title",
    "task-list-item",
    "contains-task-list",
    "md-plain",
    "md-toc",
    "emoji",
];

fn class_allowed(class: &str) -> bool {
    CLASSES.contains(&class)
        || class
            .strip_prefix("hl-")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
        || class.strip_prefix("language-").is_some_and(|rest| {
            !rest.is_empty()
                && rest.len() <= 32
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'#' | b'-' | b'_' | b'.'))
        })
}

/// Sanitize `html`. With `repo`, relative links and images (in Markdown and in raw HTML alike) are
/// rewritten to the repository's URLs; without it they are left as they are.
pub(crate) fn sanitize(html: &str, repo: Option<RepoLinks>) -> String {
    let mut builder = Builder::default();
    builder
        .add_tags(["input", "section"])
        .add_generic_attributes(["id", "class", "aria-hidden", "aria-label"])
        .add_tag_attributes("input", ["type", "checked", "disabled"])
        .add_tag_attributes("a", ["data-footnote-ref", "data-footnote-backref"])
        .add_tag_attributes("section", ["data-footnotes"])
        .add_tag_attributes("ol", ["start"])
        .add_tag_attributes("p", ["align"])
        .add_tag_attributes("div", ["align"])
        .add_tag_attributes("h1", ["align"])
        .add_tag_attributes("h2", ["align"])
        .add_tag_attributes("h3", ["align"])
        .add_tag_attributes("details", ["open"])
        .url_schemes(HashSet::from(["http", "https", "mailto"]))
        .url_relative(UrlRelative::PassThrough)
        .link_rel(Some("noopener noreferrer nofollow"))
        .attribute_filter(move |element, attribute, value| -> Option<Cow<'_, str>> {
            match attribute {
                "class" => {
                    let kept: Vec<&str> = value
                        .split_ascii_whitespace()
                        .filter(|c| class_allowed(c))
                        .collect();
                    (!kept.is_empty()).then(|| Cow::Owned(kept.join(" ")))
                }
                "id" => Some(prefixed(value)),
                "href" if element == "a" => {
                    if let Some(fragment) = value.strip_prefix('#') {
                        return Some(Cow::Owned(format!("#{}", prefixed(fragment))));
                    }
                    match repo.as_ref().and_then(|r| r.resolve(value, Target::Link)) {
                        Some(url) => Some(Cow::Owned(url)),
                        None => Some(Cow::Borrowed(value)),
                    }
                }
                "src" if element == "img" => {
                    match repo.as_ref().and_then(|r| r.resolve(value, Target::Embed)) {
                        Some(url) => Some(Cow::Owned(url)),
                        None => Some(Cow::Borrowed(value)),
                    }
                }
                // The only input is the task list's checkbox, whatever the document claims.
                "type" if element == "input" => Some(Cow::Borrowed("checkbox")),
                _ => Some(Cow::Borrowed(value)),
            }
        });
    builder.clean(html).to_string()
}

fn prefixed(id: &str) -> Cow<'_, str> {
    if id.starts_with(ID_PREFIX) {
        Cow::Borrowed(id)
    } else {
        Cow::Owned(format!("{ID_PREFIX}{id}"))
    }
}
