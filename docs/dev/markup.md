# Highlighting and Markdown (`cove-markup`)

`cove-markup` turns untrusted text into HTML that is safe to put into a page. It is a leaf foundation: it
depends on no other workspace crate (checked by `crates/cove-test/tests/architecture.rs`), knows no SQL, no
git and no routes. Callers pass text, a content id and a context; they get HTML back. The engine choice is in
[ADR 0009](../adr/0009-syntax-highlighting-engine.md).

## Highlighting

```rust
let highlighter = Highlighter::default();           // Limits: 2 MiB, 2 s; 32 MiB cache
let code = highlighter.highlight(Some(blob_id), Some("src/main.rs"), &text);
code.html();       // <span class="hl-keyword">fn</span> ... escaped, newlines kept, no span across a line
code.lines();      // the HTML of each line
code.fallback();   // None, or why it is plain: UnknownLanguage, TooLarge, Timeout, TooDeep, Unavailable
```

- Language: modeline, then file name (extension or well-known name), then shebang (`detect`). Code fences use
  `Language::from_name` (`rs`, `py`, `sh`, ...). 16 languages, see `Language::ALL`.
- Over the budget or unknown: the content as escaped plain text, same line structure. A timeout is not cached.
- YAML nested deeper than 100 block levels (`MAX_YAML_DEPTH`) is shown plain (`TooDeep`): the tree-sitter YAML
  scanner keeps its state in a fixed 1024-byte buffer that overflows at about 250 levels (abort, or memory
  corruption in a build without assertions). Found by the fuzz target.
- The cache key is the caller's content id plus the language; the id must identify the content.
- Styles: `crates/cove-web/assets/css/highlight.css` (light and dark). Add a language: a grammar crate in the
  workspace `Cargo.toml`, a variant in `language.rs`, a line in `highlight.rs::build`, a sample in its test.

## Markdown

```rust
let renderer = MarkdownRenderer::default();
let ctx = RenderContext::document(RepoLinks { blob_base, tree_base, raw_base, dir });   // or ::comment()
let out = renderer.render(Some(blob_id), &markdown, &ctx);
out.html();        // sanitized; put it inside <div class="markdown"> (markdown.css)
out.toc();         // headings: level, text, id; out.toc_html() for a ready list
let html = link_references(out.html(), |r| match r { Reference::Mention(n) => ..., Reference::Issue(i) => ... });
```

- comrak with tables, task lists, strikethrough, autolinks, footnotes, alerts, emoji shortcodes, heading
  anchors. Raw HTML is accepted and sanitized (READMEs use `<img width>`, `<details>`).
- **Nesting**: the sanitizer's HTML parser is quadratic in the depth, so a document whose markup nests more
  than 100 elements (`MAX_NESTING`; blockquotes, lists, raw tags) is shown as escaped text in
  `<pre class="md-plain">`, like one that is too large. Every user text (README, wiki, comment, issue and
  review body, render API and tool) goes through `MarkdownRenderer::render`, so one guard covers them all.
- **Sanitizer** (`ammonia`, allow-list): http, https and mailto links only (no `javascript:`, `data:`); no
  `style`, `target`, event handlers, forms, svg, math, scripts; `rel="noopener noreferrer nofollow"` on every
  link; every `id` and every `#fragment` link gets the prefix `user-content-`; only the classes the renderer
  writes (`hl-*`, `language-*`, `markdown-alert*`, `anchor`, `footnote*`, ...) survive; an `input` is always a
  checkbox. The corpus in `crates/cove-markup/tests/markdown.rs` (known XSS vectors, checked structurally on
  the parsed output) must stay green; add a vector there for every new report.
- **Documents** rewrite relative links and images, in Markdown and in raw HTML, through `RepoLinks`: links to
  `blob_base`, links ending in `/` to `tree_base`, images to `raw_base`, paths relative to `dir`, `..` stops
  at the root. **Comments** (issues) are not rewritten and keep single line breaks.
- **References**: this crate does not link `@name` and `#123`. `link_references` runs over the sanitized HTML
  (outside `code`, `pre` and `a`) and hands each reference to the caller, who returns the HTML to insert. The
  returned HTML is not escaped again: build it from escaped values. Run it per request, after the cache.
- **Commit references** (E07.24) are two more `Reference` variants: `Commit(id)` (7 to 40 lower-case hex digits,
  at least one a digit, as a word of its own; a trailing `.` is not part of it) and `RepoCommit { owner, repo, sha }`
  (`owner/repo@id`). Existence and visibility are the caller's business (`pages/markup.rs` asks
  `code::resolve_revision` with the viewer's actor, so an unreadable repository is "not found" like a missing
  commit, and caps the lookups per page at 24).
- The cache key is the content id plus the whole `RenderContext`; without an id nothing is cached. Documents
  over 1 MiB are shown as an escaped `<pre class="md-plain">`.
