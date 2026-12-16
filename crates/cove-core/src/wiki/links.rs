//! Wiki links (E17.1): `[[Page]]`, `[[Text|Page]]`, `[[Text|https://example.org]]` and `[[image.png]]`
//! (Gollum and Gitea syntax) turned into Markdown, before the text is rendered.
//!
//! [`expand_links`] works on the text alone, never on the state of the wiki, so the rendered result can
//! be cached by the content id of the page. A link to a page that does not exist is an ordinary link; the
//! page it leads to offers to create it. Page links are written relative to the root of the wiki (a
//! leading `/`), so they work from pages in folders too. Code (fenced blocks and inline spans) is left
//! alone.

use super::names::canonical_name;

/// The longest wiki link taken as one (longer text between the brackets is left as written).
const MAX_LINK_CHARS: usize = 512;

/// Image file endings that make `[[x.png]]` an image.
const IMAGE_ENDINGS: &[&str] = &[".png", ".jpg", ".jpeg", ".gif", ".webp"];

/// What a link points at, found by [`parse_link`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// A page of this wiki: its canonical name and an optional `#fragment`.
    Page {
        /// The canonical name (see [`canonical_name`]).
        name: String,
        /// The part after `#`, empty when none.
        fragment: String,
    },
    /// A file of the wiki shown as an image.
    Image(String),
    /// A web address.
    External(String),
}

/// A parsed `[[...]]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiLink {
    /// The text shown; for a link without text the target as written.
    pub text: String,
    /// Where it leads.
    pub target: LinkTarget,
}

/// Reads the text between `[[` and `]]`. `None` when it is no usable link (empty, a name a page cannot
/// have).
pub fn parse_link(inner: &str) -> Option<WikiLink> {
    let inner = inner.trim();
    if inner.is_empty() || inner.chars().count() > MAX_LINK_CHARS || inner.contains(['\n', '[', ']']) {
        return None;
    }
    let (first, second) = match inner.split_once('|') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (inner, None),
    };
    // `[[Text|target]]`; Gollum's order. An address on the left is accepted too (`[[url|Text]]`).
    let (text, target) = match second {
        Some(second) if is_url(first) && !is_url(second) => (second, first),
        Some(second) => (first, second),
        None => (first, first),
    };
    if text.is_empty() || target.is_empty() {
        return None;
    }
    if is_url(target) {
        return Some(WikiLink {
            text: text.to_owned(),
            target: LinkTarget::External(target.to_owned()),
        });
    }
    let (path, fragment) = target.split_once('#').unwrap_or((target, ""));
    let lower = path.to_ascii_lowercase();
    if IMAGE_ENDINGS.iter().any(|e| lower.ends_with(e)) {
        let path = super::names::check_asset_path(path).ok()?;
        return Some(WikiLink {
            text: if second.is_some() {
                text.to_owned()
            } else {
                String::new()
            },
            target: LinkTarget::Image(path),
        });
    }
    let name = canonical_name(path).ok()?;
    Some(WikiLink {
        text: text.to_owned(),
        target: LinkTarget::Page {
            name,
            fragment: fragment.to_owned(),
        },
    })
}

fn is_url(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
}

/// Escapes what would end a Markdown link text or destination early.
fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '[' | ']' | '\\' | '`' | '*' | '_' | '<' | '>') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn encode_destination(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            c => out.push(c),
        }
    }
    out
}

fn markdown_of(link: &WikiLink) -> String {
    match &link.target {
        LinkTarget::Page { name, fragment } => {
            let mut destination = format!("/{}", encode_destination(name));
            if !fragment.is_empty() {
                destination.push('#');
                destination.push_str(&encode_destination(fragment));
            }
            format!("[{}]({destination})", escape_text(&link.text))
        }
        LinkTarget::Image(path) => {
            format!("![{}](/{})", escape_text(&link.text), encode_destination(path))
        }
        LinkTarget::External(url) => {
            format!("[{}]({})", escape_text(&link.text), encode_destination(url))
        }
    }
}

/// Replaces the wiki links of `markdown` by Markdown links and images, outside code.
pub fn expand_links(markdown: &str) -> String {
    if !markdown.contains("[[") {
        return markdown.to_owned();
    }
    let mut out = String::with_capacity(markdown.len() + 64);
    let mut fence: Option<(char, usize)> = None;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if indent <= 3
            && let Some(c) = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))
        {
            let run = trimmed.chars().take_while(|x| *x == c).count();
            if run >= 3 {
                match fence {
                    None => {
                        fence = Some((c, run));
                        out.push_str(line);
                        continue;
                    }
                    Some((open, len)) if open == c && run >= len && trimmed[run..].trim().is_empty() => {
                        fence = None;
                        out.push_str(line);
                        continue;
                    }
                    _ => {}
                }
            }
        }
        if fence.is_some() || line.starts_with("    ") || line.starts_with('\t') {
            out.push_str(line);
        } else {
            expand_line(line, &mut out);
        }
    }
    out
}

/// One line outside fenced code: inline code spans stay as they are.
fn expand_line(line: &str, out: &mut String) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'`' => {
                let run = bytes[i..].iter().take_while(|b| **b == b'`').count();
                let marker = &line[i..i + run];
                match line[i + run..].find(marker) {
                    Some(end) => {
                        let stop = i + run + end + run;
                        out.push_str(&line[i..stop]);
                        i = stop;
                    }
                    None => {
                        out.push_str(&line[i..i + run]);
                        i += run;
                    }
                }
            }
            b'[' if bytes.get(i + 1) == Some(&b'[') => {
                if let Some(end) = line[i + 2..].find("]]")
                    && let Some(link) = parse_link(&line[i + 2..i + 2 + end])
                {
                    out.push_str(&markdown_of(&link));
                    i += 2 + end + 2;
                    continue;
                }
                out.push('[');
                i += 1;
            }
            _ => {
                let c = line[i..].chars().next().unwrap_or(' ');
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
}

/// The names of the pages `markdown` links to with wiki links, in order of appearance, without
/// duplicates and without code. For "what links here" style checks and tests.
pub fn page_links(markdown: &str) -> Vec<String> {
    let expanded_source = markdown;
    let mut found: Vec<String> = Vec::new();
    let mut fence = false;
    for line in expanded_source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        let mut rest = line;
        while let Some(start) = rest.find("[[") {
            let after = &rest[start + 2..];
            let Some(end) = after.find("]]") else { break };
            if let Some(WikiLink {
                target: LinkTarget::Page { name, .. },
                ..
            }) = parse_link(&after[..end])
                && !found.contains(&name)
            {
                found.push(name);
            }
            rest = &after[end + 2..];
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_links_become_markdown() {
        assert_eq!(expand_links("See [[Home]]."), "See [Home](/Home).");
        assert_eq!(
            expand_links("[[Install notes]] and [[the guide|guide/Setup#top]]"),
            "[Install notes](/Install-notes) and [the guide](/guide/Setup#top)"
        );
    }

    #[test]
    fn images_and_addresses() {
        assert_eq!(expand_links("[[images/a b.png]]"), "![](/images/a-b.png)");
        assert_eq!(expand_links("[[A logo|logo.png]]"), "![A logo](/logo.png)");
        assert_eq!(
            expand_links("[[Example|https://example.org/a_(b)]]"),
            "[Example](https://example.org/a_%28b%29)"
        );
        assert_eq!(
            expand_links("[[https://example.org|Example]]"),
            "[Example](https://example.org)"
        );
    }

    #[test]
    fn code_is_left_alone() {
        let text = "`[[Home]]` and [[Home]]\n```\n[[Home]]\n```\n    [[Home]]\n~~~\n[[x]]\n~~~\n[[Last]]";
        assert_eq!(
            expand_links(text),
            "`[[Home]]` and [Home](/Home)\n```\n[[Home]]\n```\n    [[Home]]\n~~~\n[[x]]\n~~~\n[Last](/Last)"
        );
    }

    #[test]
    fn what_is_not_a_link_stays() {
        for text in [
            "[[]]",
            "[[ ]]",
            "[[a/../b]]",
            "[[a:b]]",
            "[[unclosed",
            "[[a\nb]]",
            "[[[x]]]",
        ] {
            // Nothing that is not a valid link may change the text, except a valid link inside.
            let out = expand_links(text);
            assert!(!out.contains("](/..") && !out.contains("](/a:b"), "{text}: {out}");
        }
        assert_eq!(expand_links("[[]] [[a:b]]"), "[[]] [[a:b]]");
        assert_eq!(expand_links("no links"), "no links");
    }

    #[test]
    fn text_is_escaped() {
        assert_eq!(expand_links("[[a*b|Page]]"), "[a\\*b](/Page)");
    }

    #[test]
    fn page_links_lists_targets_once() {
        assert_eq!(
            page_links("[[A]] [[b|B c]] [[A]] [[x.png]] [[Y|https://e.org]]\n```\n[[Z]]\n```\n"),
            ["A", "B-c"]
        );
    }
}
