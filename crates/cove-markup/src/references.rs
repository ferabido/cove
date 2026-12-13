//! The hook that turns `@name` and `#123` in rendered text into links.
//!
//! The renderer does not know users or issues, and its output is cached; the caller (the issue page)
//! looks the references up per request and runs this over the sanitized HTML.

/// A reference found in text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reference<'a> {
    /// `@name`: the name without the `@`.
    Mention(&'a str),
    /// `#123`: the number.
    Issue(u64),
}

/// Replace references in sanitized HTML (as [`crate::Rendered::html`] returns it).
///
/// `link` gets each reference found in running text and returns the HTML to put in its place (`None` keeps
/// the text). Text inside `<code>`, `<pre>` and `<a>` is skipped, so references in code and in links stay
/// as written. **The returned HTML is inserted as it is**: the caller must build it from escaped values
/// (an `href` it made itself, the name escaped), never from the markup text.
pub fn link_references(html: &str, mut link: impl FnMut(&Reference<'_>) -> Option<String>) -> String {
    let mut out = String::with_capacity(html.len() + html.len() / 16);
    let mut skip_depth = 0usize;
    let mut rest = html;
    while !rest.is_empty() {
        if rest.starts_with('<') {
            let end = tag_end(rest);
            let tag = &rest[..end];
            if let Some((name, closing)) = tag_name(tag)
                && matches!(name.as_str(), "code" | "pre" | "a")
            {
                if closing {
                    skip_depth = skip_depth.saturating_sub(1);
                } else if !tag.ends_with("/>") {
                    skip_depth += 1;
                }
            }
            out.push_str(tag);
            rest = &rest[end..];
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let text = &rest[..end];
            if skip_depth == 0 {
                link_text(text, &mut link, &mut out);
            } else {
                out.push_str(text);
            }
            rest = &rest[end..];
        }
    }
    out
}

/// The length of the tag at the start of `s` (which starts with `<`), honouring quoted attribute values.
fn tag_end(s: &str) -> usize {
    // Comments and the like: up to the next `>`.
    let mut quote: Option<u8> = None;
    for (i, b) in s.bytes().enumerate().skip(1) {
        match (quote, b) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(b),
            (None, b'>') => return i + 1,
            _ => {}
        }
    }
    s.len()
}

/// The lower-case tag name and whether it is a closing tag.
fn tag_name(tag: &str) -> Option<(String, bool)> {
    let inner = tag.strip_prefix('<')?;
    let (closing, inner) = match inner.strip_prefix('/') {
        Some(rest) => (true, rest),
        None => (false, inner),
    };
    let name: String = inner
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    (!name.is_empty()).then_some((name, closing))
}

fn link_text(text: &str, link: &mut impl FnMut(&Reference<'_>) -> Option<String>, out: &mut String) {
    let bytes = text.as_bytes();
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if (b == b'@' || b == b'#') && boundary_before(text, i) {
            let start = i + 1;
            let end = start
                + text[start..]
                    .bytes()
                    .take_while(|c| c.is_ascii_alphanumeric() || (b == b'@' && matches!(c, b'-' | b'_')))
                    .count();
            let token = &text[start..end];
            // Not part of a longer word or an entity: `#123abc`, `@bob_`, `&#35;`.
            let reference = if b == b'@' {
                (!token.is_empty()
                    && token.len() <= 64
                    && !token.ends_with(['-', '_'])
                    && token.starts_with(|c: char| c.is_ascii_alphanumeric()))
                .then_some(Reference::Mention(token))
            } else {
                (!token.is_empty()
                    && token.len() <= 18
                    && token.bytes().all(|c| c.is_ascii_digit())
                    && !text[end..].starts_with(['_', '-']))
                .then(|| token.parse().ok().map(Reference::Issue))
                .flatten()
            };
            if let Some(reference) = reference
                && let Some(html) = link(&reference)
            {
                out.push_str(&text[copied..i]);
                out.push_str(&html);
                copied = end;
                i = end;
                continue;
            }
            i = end.max(i + 1);
            continue;
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
}

/// A reference starts a word: at the start of the text or after a space, an opening bracket or a quote.
fn boundary_before(text: &str, at: usize) -> bool {
    match text[..at].chars().next_back() {
        None => true,
        Some(c) => c.is_whitespace() || matches!(c, '(' | '[' | '{' | '"' | '\'' | ','),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(html: &str) -> String {
        link_references(html, |r| match r {
            Reference::Mention(name) => Some(format!("<a href=\"/{name}\">@{name}</a>")),
            Reference::Issue(n) if *n < 1000 => Some(format!("<a href=\"/i/{n}\">#{n}</a>")),
            Reference::Issue(_) => None,
        })
    }

    #[test]
    fn links_in_running_text() {
        assert_eq!(
            run("<p>Hi @bob, see #12 and (#7).</p>"),
            "<p>Hi <a href=\"/bob\">@bob</a>, see <a href=\"/i/12\">#12</a> and (<a href=\"/i/7\">#7</a>).</p>"
        );
        assert_eq!(
            run("<p><strong>@a-b</strong></p>"),
            "<p><strong><a href=\"/a-b\">@a-b</a></strong></p>"
        );
        // The hook can decline.
        assert_eq!(run("<p>#5000</p>"), "<p>#5000</p>");
    }

    #[test]
    fn skips_code_links_and_fragments_of_words() {
        for html in [
            "<p><code>@bob #1</code></p>",
            "<pre><code>#12 @x\n</code></pre>",
            "<p><a href=\"/x\">see #12 @bob</a></p>",
            "<p>mail me@bob.example or a#1 or abc@def</p>",
            "<p>#12abc #12_x @bob_ &amp;#35;12</p>",
            "<p><img alt=\"@bob #1\" src=\"/x\"></p>",
            "<p><span title=\"a > @bob\">x</span></p>",
        ] {
            assert_eq!(run(html), html, "{html}");
        }
    }

    #[test]
    fn text_after_a_closed_link_or_code_is_linked_again() {
        assert_eq!(
            run("<p><code>x</code> #3 <a href=\"/q\">y</a> @z</p>"),
            "<p><code>x</code> <a href=\"/i/3\">#3</a> <a href=\"/q\">y</a> <a href=\"/z\">@z</a></p>"
        );
    }
}
