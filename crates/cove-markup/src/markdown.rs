//! Markdown to safe HTML: comrak with GitHub's extensions, the highlighter for code blocks, the
//! sanitizer, and a cache.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::sync::Arc;

use comrak::adapters::{SyntaxHighlightMeta, SyntaxHighlighterAdapter};
use comrak::nodes::{AstNode, NodeValue};
use comrak::options::Plugins;
use comrak::{Anchorizer, Arena, Options, format_html_with_plugins, parse_document};

use crate::cache::ByteCache;
use crate::highlight::{Highlighter, escape_into};
use crate::language::Language;
use crate::links::RepoLinks;
use crate::sanitize::{ID_PREFIX, MAX_NESTING, nesting_exceeds, sanitize};

/// What is being rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// A file of a repository (a README, a wiki page): relative links resolve against the repository,
    /// a line break needs a blank line or two spaces.
    Document,
    /// A user's comment (an issue, a review): no link rewriting, and a single line break is a line break.
    Comment,
}

/// Everything besides the text that decides how it is rendered; part of the cache key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RenderContext {
    mode: Mode,
    repo: Option<RepoLinks>,
}

impl RenderContext {
    /// A document inside a repository: relative links and images are rewritten through `repo`.
    pub fn document(repo: RepoLinks) -> Self {
        RenderContext {
            mode: Mode::Document,
            repo: Some(repo),
        }
    }

    /// A document without a repository (no rewriting).
    pub fn standalone_document() -> Self {
        RenderContext {
            mode: Mode::Document,
            repo: None,
        }
    }

    /// A comment: no link rewriting.
    pub fn comment() -> Self {
        RenderContext {
            mode: Mode::Comment,
            repo: None,
        }
    }

    /// The mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }
}

/// A heading of the document, for a table of contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    /// 1 to 6.
    pub level: u8,
    /// The heading's text without markup.
    pub text: String,
    /// The id of the heading's anchor in the HTML (`user-content-…`); link to `#id`.
    pub id: String,
}

/// The result of rendering: sanitized HTML and the headings.
#[derive(Debug, PartialEq, Eq)]
pub struct Rendered {
    html: String,
    toc: Vec<TocEntry>,
}

impl Rendered {
    /// The sanitized HTML, safe to put into a page as it is.
    pub fn html(&self) -> &str {
        &self.html
    }

    /// The headings in document order.
    pub fn toc(&self) -> &[TocEntry] {
        &self.toc
    }

    /// The table of contents as a list (`<li class="md-toc-level-N">` per heading, N from 1 for the
    /// shallowest level used), `None` when the document has fewer than two headings.
    pub fn toc_html(&self) -> Option<String> {
        if self.toc.len() < 2 {
            return None;
        }
        let base = self.toc.iter().map(|e| e.level).min().unwrap_or(1);
        let mut out = String::from("<nav class=\"md-toc\" aria-label=\"Contents\"><ul>");
        for entry in &self.toc {
            let _ = write!(
                out,
                "<li class=\"md-toc-level-{}\"><a href=\"#",
                entry.level - base + 1
            );
            escape_into(&mut out, &entry.id);
            out.push_str("\">");
            escape_into(&mut out, &entry.text);
            out.push_str("</a></li>");
        }
        out.push_str("</ul></nav>");
        Some(out)
    }
}

/// Markdown renderer: owns a highlighter and the cache of rendered documents.
pub struct MarkdownRenderer {
    highlighter: Arc<Highlighter>,
    max_bytes: usize,
    cache: ByteCache<Arc<Rendered>>,
}

impl Default for MarkdownRenderer {
    fn default() -> Self {
        MarkdownRenderer::new(Arc::new(Highlighter::default()), 1024 * 1024, 32 * 1024 * 1024)
    }
}

impl MarkdownRenderer {
    /// A renderer highlighting code blocks with `highlighter`, showing documents larger than `max_bytes`
    /// as plain text, and caching at most `cache_bytes` of HTML.
    pub fn new(highlighter: Arc<Highlighter>, max_bytes: usize, cache_bytes: usize) -> Self {
        MarkdownRenderer {
            highlighter,
            max_bytes,
            cache: ByteCache::new(cache_bytes),
        }
    }

    /// Render `markdown`. `content_id` (a blob id for a file; none for a comment that is rendered once)
    /// keys the cache together with the context. The id must identify the text.
    pub fn render(&self, content_id: Option<&str>, markdown: &str, context: &RenderContext) -> Arc<Rendered> {
        let key = content_id.map(|id| format!("{id}\0{context:?}"));
        if let Some(hit) = key.as_deref().and_then(|k| self.cache.get(k)) {
            return hit;
        }
        let rendered = Arc::new(self.render_uncached(markdown, context));
        if let Some(key) = key {
            let size = rendered.html.len() + key.len() + rendered.toc.len() * 64;
            self.cache.insert(key, rendered.clone(), size);
        }
        rendered
    }

    fn render_uncached(&self, markdown: &str, context: &RenderContext) -> Rendered {
        if markdown.len() > self.max_bytes {
            return plain(markdown);
        }
        let options = options(context);
        let adapter = Adapter {
            highlighter: &self.highlighter,
        };
        let mut plugins = Plugins::default();
        plugins.render.codefence_syntax_highlighter = Some(&adapter);

        let arena = Arena::new();
        let root = parse_document(&arena, markdown, &options);
        let toc = collect_toc(root);
        let mut raw = String::new();
        // Writing to a String does not fail.
        let _ = format_html_with_plugins(root, &options, &mut raw, &plugins);
        // Markup nested deeper than any document is, is shown as text (see `MAX_NESTING`).
        if nesting_exceeds(&raw, MAX_NESTING) {
            return plain(markdown);
        }
        Rendered {
            html: sanitize(&raw, context.repo.clone()),
            toc,
        }
    }
}

/// The text as it is, escaped, without headings.
fn plain(markdown: &str) -> Rendered {
    let mut html = String::from("<pre class=\"md-plain\">");
    escape_into(&mut html, markdown);
    html.push_str("</pre>");
    Rendered {
        html,
        toc: Vec::new(),
    }
}

fn options(context: &RenderContext) -> Options<'static> {
    let mut options = Options::default();
    let ext = &mut options.extension;
    ext.table = true;
    ext.tasklist = true;
    ext.strikethrough = true;
    ext.autolink = true;
    ext.footnotes = true;
    ext.alerts = true;
    ext.shortcodes = true;
    ext.header_id_prefix = Some(ID_PREFIX.to_string());
    ext.header_id_prefix_in_href = true;
    // Raw HTML is passed on and left to the sanitizer: READMEs use `<img width>`, `<details>`, `<br>`.
    options.render.r#unsafe = true;
    options.render.hardbreaks = context.mode == Mode::Comment;
    options
}

/// The headings of the document with the ids comrak gives their anchors.
fn collect_toc<'a>(root: &'a AstNode<'a>) -> Vec<TocEntry> {
    let mut anchorizer = Anchorizer::new();
    let mut toc = Vec::new();
    for node in root.descendants() {
        let level = match &node.data.borrow().value {
            NodeValue::Heading(h) => h.level,
            _ => continue,
        };
        let mut text = String::new();
        for child in node.descendants() {
            match &child.data.borrow().value {
                NodeValue::Text(t) => text.push_str(t),
                NodeValue::Code(c) => text.push_str(&c.literal),
                NodeValue::SoftBreak | NodeValue::LineBreak => text.push(' '),
                _ => {}
            }
        }
        let id = format!("{ID_PREFIX}{}", anchorizer.anchorize(&text));
        toc.push(TocEntry { level, text, id });
    }
    toc
}

/// Code blocks go through the highlighter; unknown languages are escaped plain text.
struct Adapter<'h> {
    highlighter: &'h Highlighter,
}

impl SyntaxHighlighterAdapter for Adapter<'_> {
    fn write_highlighted(
        &self,
        output: &mut dyn fmt::Write,
        highlight: &SyntaxHighlightMeta<'_>,
    ) -> fmt::Result {
        let language = Language::from_name(highlight.lang);
        let out = self.highlighter.highlight_as(None, language, highlight.code);
        output.write_str(out.html())
    }

    fn write_pre_tag(
        &self,
        output: &mut dyn fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        attributes: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        write_tag(output, "pre", attributes)
    }

    fn write_code_tag(
        &self,
        output: &mut dyn fmt::Write,
        _highlight: &SyntaxHighlightMeta<'_>,
        attributes: BTreeMap<&str, Cow<'_, str>>,
    ) -> fmt::Result {
        write_tag(output, "code", attributes)
    }
}

fn write_tag(
    output: &mut dyn fmt::Write,
    name: &str,
    attributes: BTreeMap<&str, Cow<'_, str>>,
) -> fmt::Result {
    write!(output, "<{name}")?;
    for (key, value) in attributes {
        let mut escaped = String::new();
        escape_into(&mut escaped, &value);
        write!(output, " {key}=\"{escaped}\"")?;
    }
    output.write_char('>')
}
