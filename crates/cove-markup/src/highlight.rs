//! Syntax highlighting with tree-sitter (ADR 0009): class-based HTML, a size and time budget with a
//! plain escaped fallback, and an in-memory cache keyed by a caller-supplied content id.

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use tree_sitter_highlight::{
    Error as HighlightError, HighlightConfiguration, HighlightEvent, Highlighter as TsHighlighter,
};

use crate::cache::ByteCache;
use crate::language::{Language, detect};

/// The capture names the highlighter recognizes, with the CSS class each is rendered as. A grammar's
/// capture such as `keyword.control` matches the longest listed prefix, here `keyword`.
const CLASSES: &[(&str, &str)] = &[
    ("attribute", "hl-attribute"),
    ("comment", "hl-comment"),
    ("constant.builtin", "hl-constant-builtin"),
    ("constant", "hl-constant"),
    ("constructor", "hl-type"),
    ("embedded", "hl-embedded"),
    ("escape", "hl-escape"),
    ("function.builtin", "hl-function-builtin"),
    ("function", "hl-function"),
    ("keyword", "hl-keyword"),
    ("label", "hl-label"),
    ("module", "hl-type"),
    ("number", "hl-number"),
    ("operator", "hl-operator"),
    ("property", "hl-property"),
    // Punctuation is left unmarked: it is a third of all tokens and not worth the bytes.
    ("punctuation", ""),
    ("string.escape", "hl-escape"),
    ("string.special", "hl-string-special"),
    ("string", "hl-string"),
    ("tag", "hl-tag"),
    ("type.builtin", "hl-type-builtin"),
    ("type", "hl-type"),
    ("variable.builtin", "hl-variable-builtin"),
    ("variable.parameter", "hl-variable-parameter"),
    ("variable", "hl-variable"),
];

/// Why the result is plain, escaped text instead of highlighted code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// No language was given or detected.
    UnknownLanguage,
    /// The content is larger than [`Limits::max_bytes`].
    TooLarge,
    /// Highlighting did not finish within [`Limits::budget`].
    Timeout,
    /// The content nests deeper than the grammar's scanner can keep state for (YAML with more than 100
    /// block levels); highlighting it would corrupt memory inside the C scanner.
    TooDeep,
    /// The grammar or its query could not be loaded (a defect, never expected).
    Unavailable,
}

/// The size and time budget of one highlighting call.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Content larger than this is shown plain.
    pub max_bytes: usize,
    /// Wall-clock time after which highlighting is abandoned and the content shown plain.
    pub budget: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_bytes: 2 * 1024 * 1024,
            budget: Duration::from_secs(2),
        }
    }
}

/// Highlighted (or plain) code as HTML.
///
/// [`html`](Self::html) holds the HTML-escaped code. Newlines are kept as they are and no element spans
/// a newline, so [`lines`](Self::lines) yields self-contained HTML per source line.
#[derive(Debug, PartialEq, Eq)]
pub struct HighlightedCode {
    html: String,
    language: Option<Language>,
    fallback: Option<Fallback>,
}

impl HighlightedCode {
    /// The HTML. Highlighted tokens are `<span class="hl-…">`; everything is escaped.
    pub fn html(&self) -> &str {
        &self.html
    }

    /// The HTML of each source line, without the line break (like [`str::lines`]).
    pub fn lines(&self) -> impl Iterator<Item = &str> {
        self.html.lines()
    }

    /// The language used, if one was found (also set when the fallback was a timeout or a size limit).
    pub fn language(&self) -> Option<Language> {
        self.language
    }

    /// Why the code is plain, or `None` when it is highlighted.
    pub fn fallback(&self) -> Option<Fallback> {
        self.fallback
    }

    /// Whether tokens are marked up (false for the plain fallback).
    pub fn is_highlighted(&self) -> bool {
        self.fallback.is_none()
    }
}

/// The highlighter: limits, grammars (loaded on first use) and the cache of results.
pub struct Highlighter {
    limits: Limits,
    cache: ByteCache<Arc<HighlightedCode>>,
}

/// Default cache size: 32 MiB of HTML.
const DEFAULT_CACHE_BYTES: usize = 32 * 1024 * 1024;

impl Default for Highlighter {
    fn default() -> Self {
        Highlighter::new(Limits::default(), DEFAULT_CACHE_BYTES)
    }
}

impl Highlighter {
    /// A highlighter with these limits and a cache of at most `cache_bytes` of HTML.
    pub fn new(limits: Limits, cache_bytes: usize) -> Self {
        Highlighter {
            limits,
            cache: ByteCache::new(cache_bytes),
        }
    }

    /// The limits in force.
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Highlight `content`, detecting the language from the modeline, the `file_name` and the shebang
    /// line. `content_id` (a blob id, say) keys the cache; without one nothing is cached. The id must
    /// identify the content: the same id with different content returns the first result.
    pub fn highlight(
        &self,
        content_id: Option<&str>,
        file_name: Option<&str>,
        content: &str,
    ) -> Arc<HighlightedCode> {
        self.highlight_as(content_id, detect(file_name, content), content)
    }

    /// Highlight `content` as `language` (`None` renders plain text).
    pub fn highlight_as(
        &self,
        content_id: Option<&str>,
        language: Option<Language>,
        content: &str,
    ) -> Arc<HighlightedCode> {
        let key = content_id.map(|id| format!("{id}\0{}", language.map_or("", Language::name)));
        if let Some(hit) = key.as_deref().and_then(|k| self.cache.get(k)) {
            return hit;
        }
        let result = Arc::new(self.render(language, content));
        // A timeout depends on the machine's load, not on the content: do not remember it.
        if let Some(key) = key
            && result.fallback != Some(Fallback::Timeout)
        {
            let size = result.html.len() + key.len();
            self.cache.insert(key, result.clone(), size);
        }
        result
    }

    fn render(&self, language: Option<Language>, content: &str) -> HighlightedCode {
        let Some(lang) = language else {
            return plain(None, Fallback::UnknownLanguage, content);
        };
        if content.len() > self.limits.max_bytes {
            return plain(language, Fallback::TooLarge, content);
        }
        if lang == Language::Yaml && yaml_depth_exceeds(content, MAX_YAML_DEPTH) {
            return plain(language, Fallback::TooDeep, content);
        }
        let Some(config) = config(lang) else {
            return plain(language, Fallback::Unavailable, content);
        };
        match run(config, content, self.limits.budget) {
            Ok(html) => HighlightedCode {
                html,
                language,
                fallback: None,
            },
            Err(HighlightError::Cancelled) => plain(language, Fallback::Timeout, content),
            Err(_) => plain(language, Fallback::Unavailable, content),
        }
    }
}

/// Block nesting (open indentation levels and indicators) above which YAML is shown plain.
///
/// The tree-sitter YAML scanner keeps one 4-byte entry per block level in the state that tree-sitter
/// copies into a fixed 1024-byte buffer after every token. Past roughly 250 levels the state no longer
/// fits: tree-sitter asserts (abort) where assertions are on, and writes past the buffer where they are
/// not (SIGSEGV; found by the fuzz target E20.9). Real files nest a handful of levels.
const MAX_YAML_DEPTH: usize = 100;

/// Whether `content` (YAML) nests more than `limit` block levels, estimated without parsing. Every
/// column at which a line starts a value or has an indicator (`-`, `?` or `:` before a blank) opens a
/// level that stays open until a later line starts at the same or an earlier column. The estimate takes
/// indicators wherever they are (inside quotes, after junk): an over-estimate only shows a file plain,
/// an under-estimate would let the scanner overflow.
fn yaml_depth_exceeds(content: &str, limit: usize) -> bool {
    let mut open: Vec<usize> = Vec::new();
    for line in content.lines() {
        let bytes = line.as_bytes();
        let first = bytes
            .iter()
            .position(|b| !matches!(b, b' ' | b'\t'))
            .unwrap_or(bytes.len());
        if first == bytes.len() || bytes[first] == b'#' {
            continue;
        }
        for column in std::iter::once(first).chain((first..bytes.len()).filter(|&i| {
            matches!(bytes[i], b'-' | b'?' | b':') && matches!(bytes.get(i + 1), None | Some(b' ' | b'\t'))
        })) {
            while open.last().is_some_and(|&last| last >= column) {
                open.pop();
            }
            open.push(column);
        }
        if open.len() > limit {
            return true;
        }
    }
    false
}

/// The content as escaped plain text.
fn plain(language: Option<Language>, fallback: Fallback, content: &str) -> HighlightedCode {
    let mut html = String::with_capacity(content.len() + content.len() / 8);
    escape_into(&mut html, content);
    HighlightedCode {
        html,
        language,
        fallback: Some(fallback),
    }
}

/// Escape for element content and quoted attribute values. Carriage returns are dropped.
pub(crate) fn escape_into(out: &mut String, text: &str) {
    let mut start = 0;
    for (i, byte) in text.bytes().enumerate() {
        let replacement = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\'' => "&#39;",
            b'\r' => "",
            _ => continue,
        };
        out.push_str(&text[start..i]);
        out.push_str(replacement);
        start = i + 1;
    }
    out.push_str(&text[start..]);
}

// A cancelled parse or iteration is the only error a well-formed query can produce.
fn run(config: &HighlightConfiguration, content: &str, budget: Duration) -> Result<String, HighlightError> {
    /// Below this size the parse cannot take long enough to need a watchdog thread.
    const WATCHDOG_FROM: usize = 32 * 1024;
    let cancel = AtomicUsize::new(0);
    if content.len() < WATCHDOG_FROM {
        return render_events(config, content, &cancel);
    }
    std::thread::scope(|scope| {
        let (done, wait) = mpsc::channel::<()>();
        let cancel = &cancel;
        scope.spawn(move || {
            // The sender is dropped when the work is done: `Disconnected`, no flag. Only a timeout cancels.
            if let Err(mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(budget) {
                cancel.store(1, Ordering::Relaxed);
            }
        });
        let result = render_events(config, content, cancel);
        drop(done);
        result
    })
}

thread_local! {
    static HIGHLIGHTER: RefCell<TsHighlighter> = RefCell::new(TsHighlighter::new());
}

fn render_events(
    config: &HighlightConfiguration,
    content: &str,
    cancel: &AtomicUsize,
) -> Result<String, HighlightError> {
    HIGHLIGHTER.with(|cell| {
        let mut highlighter = cell.borrow_mut();
        let events = highlighter.highlight(config, content.as_bytes(), None, Some(cancel), |_| None)?;
        let mut html = String::with_capacity(content.len() * 2);
        let mut stack: Vec<usize> = Vec::new();
        for event in events {
            match event? {
                HighlightEvent::HighlightStart(h) => stack.push(h.0),
                HighlightEvent::HighlightEnd => {
                    stack.pop();
                }
                HighlightEvent::Source { start, end } => {
                    let class = stack.last().map(|&i| class_of(i));
                    push_text(&mut html, &content[start..end], class);
                }
            }
        }
        Ok(html)
    })
}

/// Escaped text, wrapped per line in a span of the class. No span crosses a newline.
fn push_text(html: &mut String, text: &str, class: Option<&str>) {
    let class = class.filter(|c| !c.is_empty());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            html.push('\n');
        }
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        match class {
            Some(class) => {
                html.push_str("<span class=\"");
                html.push_str(class);
                html.push_str("\">");
                escape_into(html, line);
                html.push_str("</span>");
            }
            None => escape_into(html, line),
        }
    }
}

fn class_of(index: usize) -> &'static str {
    // `configure` numbers the recognized names in the order of `NAMES`.
    NAMES.get(index).copied().map_or("", |name| {
        CLASSES
            .iter()
            .find(|(n, _)| *n == name)
            .map_or("", |(_, class)| class)
    })
}

/// The recognized names in the order handed to `configure`.
const NAMES: &[&str] = &[
    "attribute",
    "comment",
    "constant.builtin",
    "constant",
    "constructor",
    "embedded",
    "escape",
    "function.builtin",
    "function",
    "keyword",
    "label",
    "module",
    "number",
    "operator",
    "property",
    "punctuation",
    "string.escape",
    "string.special",
    "string",
    "tag",
    "type.builtin",
    "type",
    "variable.builtin",
    "variable.parameter",
    "variable",
];

/// The loaded grammar of each language, built on first use.
fn config(language: Language) -> Option<&'static HighlightConfiguration> {
    static CONFIGS: [OnceLock<Option<HighlightConfiguration>>; Language::ALL.len()] =
        [const { OnceLock::new() }; Language::ALL.len()];
    CONFIGS[language as usize]
        .get_or_init(|| build(language))
        .as_ref()
}

fn build(language: Language) -> Option<HighlightConfiguration> {
    use Language as L;
    let (lang, query): (tree_sitter_language::LanguageFn, String) = match language {
        L::Rust => (
            tree_sitter_rust::LANGUAGE,
            tree_sitter_rust::HIGHLIGHTS_QUERY.into(),
        ),
        L::Python => (
            tree_sitter_python::LANGUAGE,
            tree_sitter_python::HIGHLIGHTS_QUERY.into(),
        ),
        L::JavaScript => (
            tree_sitter_javascript::LANGUAGE,
            [
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
            ]
            .join("\n"),
        ),
        // TypeScript's query extends JavaScript's.
        L::TypeScript => (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
            [
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ]
            .join("\n"),
        ),
        L::Tsx => (
            tree_sitter_typescript::LANGUAGE_TSX,
            [
                tree_sitter_javascript::HIGHLIGHT_QUERY,
                tree_sitter_javascript::JSX_HIGHLIGHT_QUERY,
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
            ]
            .join("\n"),
        ),
        L::Go => (tree_sitter_go::LANGUAGE, tree_sitter_go::HIGHLIGHTS_QUERY.into()),
        L::C => (tree_sitter_c::LANGUAGE, tree_sitter_c::HIGHLIGHT_QUERY.into()),
        // C++'s query extends C's.
        L::Cpp => (
            tree_sitter_cpp::LANGUAGE,
            [tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_cpp::HIGHLIGHT_QUERY].join("\n"),
        ),
        L::Java => (
            tree_sitter_java::LANGUAGE,
            tree_sitter_java::HIGHLIGHTS_QUERY.into(),
        ),
        L::Ruby => (
            tree_sitter_ruby::LANGUAGE,
            tree_sitter_ruby::HIGHLIGHTS_QUERY.into(),
        ),
        L::Bash => (
            tree_sitter_bash::LANGUAGE,
            tree_sitter_bash::HIGHLIGHT_QUERY.into(),
        ),
        L::Json => (
            tree_sitter_json::LANGUAGE,
            tree_sitter_json::HIGHLIGHTS_QUERY.into(),
        ),
        L::Toml => (
            tree_sitter_toml_ng::LANGUAGE,
            tree_sitter_toml_ng::HIGHLIGHTS_QUERY.into(),
        ),
        L::Yaml => (
            tree_sitter_yaml::LANGUAGE,
            tree_sitter_yaml::HIGHLIGHTS_QUERY.into(),
        ),
        L::Css => (
            tree_sitter_css::LANGUAGE,
            tree_sitter_css::HIGHLIGHTS_QUERY.into(),
        ),
        L::Html => (
            tree_sitter_html::LANGUAGE,
            tree_sitter_html::HIGHLIGHTS_QUERY.into(),
        ),
    };
    let mut config = HighlightConfiguration::new(lang.into(), language.name(), &query, "", "").ok()?;
    config.configure(NAMES);
    Some(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_and_names_agree() {
        assert_eq!(CLASSES.len(), NAMES.len());
        for name in NAMES {
            assert!(CLASSES.iter().any(|(n, _)| n == name), "{name}");
        }
    }

    #[test]
    fn every_grammar_loads_and_marks_something_up() {
        let samples = [
            (Language::Rust, "fn main() { let x = \"s\"; }"),
            (Language::Python, "def f(x):\n    return \"s\"\n"),
            (Language::JavaScript, "const x = () => \"s\";"),
            (Language::TypeScript, "const x: number = 1;"),
            (Language::Tsx, "const x = <div className=\"a\">{1}</div>;"),
            (Language::Go, "package main\nfunc main() { x := \"s\" }"),
            (Language::C, "int main(void) { return 0; }"),
            (Language::Cpp, "class A { public: int f() const; };"),
            (Language::Java, "class A { String s = \"x\"; }"),
            (Language::Ruby, "def f\n  puts \"s\"\nend"),
            (Language::Bash, "if [ -f x ]; then echo \"s\"; fi"),
            (Language::Json, "{\"a\": [1, true, null]}"),
            (Language::Toml, "[a]\nb = \"c\"\n"),
            (Language::Yaml, "a: b\nc:\n  - d\n"),
            (Language::Css, "a { color: red; }"),
            (Language::Html, "<a href=\"x\">y</a>"),
        ];
        assert_eq!(samples.len(), Language::ALL.len());
        let highlighter = Highlighter::default();
        for (language, source) in samples {
            let out = highlighter.highlight_as(None, Some(language), source);
            assert!(out.is_highlighted(), "{language:?}: {:?}", out.fallback());
            assert!(
                out.html().contains("<span class=\"hl-"),
                "{language:?}: {}",
                out.html()
            );
        }
    }

    #[test]
    fn escapes_code_and_keeps_lines() {
        let highlighter = Highlighter::default();
        let out = highlighter.highlight_as(None, Some(Language::Rust), "// <script>&\r\nfn a() {}\n");
        assert!(!out.html().contains('<') || !out.html().contains("<script"));
        assert!(out.html().contains("&lt;script&gt;&amp;"));
        assert!(!out.html().contains('\r'));
        assert_eq!(out.lines().count(), 2);
        assert!(
            out.lines()
                .all(|l| l.matches("<span").count() == l.matches("</span>").count())
        );
    }

    #[test]
    fn cache_returns_the_same_result() {
        let highlighter = Highlighter::default();
        let a = highlighter.highlight(Some("blob1"), Some("a.rs"), "fn a() {}\n");
        let b = highlighter.highlight(Some("blob1"), Some("a.rs"), "fn a() {}\n");
        assert!(Arc::ptr_eq(&a, &b));
        // The same blob under another language is another entry.
        let c = highlighter.highlight(Some("blob1"), Some("a.py"), "fn a() {}\n");
        assert!(!Arc::ptr_eq(&a, &c));
        // Without an id nothing is cached.
        let d = highlighter.highlight(None, Some("a.rs"), "fn a() {}\n");
        let e = highlighter.highlight(None, Some("a.rs"), "fn a() {}\n");
        assert!(!Arc::ptr_eq(&d, &e));
    }
}
