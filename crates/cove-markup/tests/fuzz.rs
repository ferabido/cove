//! Fuzz-style targets (E20.9) for the Markdown renderer, the sanitizer and the highlighter, with a time
//! budget (`COVE_FUZZ_SECONDS`, default 2 per target). See `fuzz/README.md`.

#[path = "../../../fuzz/kit.rs"]
mod kit;
mod support;

use std::time::Duration;

use cove_markup::{Highlighter, MarkdownRenderer, RenderContext, RepoLinks, link_references};
use support::assert_harmless;

fn corpus(target: &str) -> Vec<Vec<u8>> {
    let seeds = kit::corpus(kit::corpus_dir(env!("CARGO_MANIFEST_DIR"), target));
    assert!(!seeds.is_empty(), "the corpus of {target} is missing");
    seeds
}

fn repo() -> RepoLinks {
    RepoLinks {
        blob_base: "/alice/app/blob/main".into(),
        tree_base: "/alice/app/tree/main".into(),
        raw_base: "/alice/app/raw/main".into(),
        dir: "docs".into(),
    }
}

const MARKDOWN_WORDS: &[&[u8]] = &[
    b"<script>",
    b"</script>",
    b"javascript:",
    b"onerror=",
    b"](",
    b"[x](",
    b"```",
    b"<!--",
    b"-->",
    b"&#x",
    b"&lt;",
    b"<svg ",
    b"<a href=\"",
    b"\" ",
    b"data:text/html,",
    b"<iframe ",
    b"[^1]",
    b"[!NOTE]",
    b"#12",
    b"@alice",
    b"\xe2\x80\xae",
    b"\0",
];

/// Whatever the text, the HTML of a document, of a comment and of a comment with references linked is
/// harmless: no script, no event handler, no dangerous URL, ids and classes of our own.
#[test]
fn markdown_output_is_always_harmless() {
    let renderer = MarkdownRenderer::default();
    let document = RenderContext::document(repo());
    let comment = RenderContext::comment();
    let standalone = RenderContext::standalone_document();
    kit::run(
        "markdown",
        &corpus("markdown"),
        MARKDOWN_WORDS,
        Duration::from_secs(5),
        |input| {
            let text = String::from_utf8_lossy(input);
            for (name, context) in [
                ("document", &document),
                ("comment", &comment),
                ("standalone", &standalone),
            ] {
                let rendered = renderer.render(None, &text, context);
                assert_harmless(rendered.html(), name);
                if let Some(toc) = rendered.toc_html() {
                    assert_harmless(&toc, "toc");
                }
            }
            // Linking references afterwards must not reopen anything.
            let rendered = renderer.render(None, &text, &comment);
            let linked = link_references(rendered.html(), |reference| {
                Some(format!("/alice/app/issues/{reference:?}").replace(['{', '}', ' ', '"', '<', '>'], "-"))
            });
            assert_harmless(&linked, "linked");
        },
    );
}

/// The highlighter never panics, whatever the language or the bytes, and its HTML is escaped text in
/// spans: no element but `span`.
#[test]
fn highlighted_code_is_escaped_text() {
    let highlighter = Highlighter::new(cove_markup::Limits::default(), 1024 * 1024);
    let names = [
        "a.rs", "a.py", "a.js", "a.ts", "a.go", "a.c", "a.cpp", "a.java", "a.rb", "a.sh", "a.json", "a.toml",
        "a.yaml", "a.css", "a.html", "a.txt", "Makefile", "a",
    ];
    kit::run(
        "highlight",
        &corpus("highlight"),
        &[
            b"\"", b"'", b"<", b"/*", b"*/", b"{", b"}", b"`", b"\\", b"\n", b"#!",
        ],
        Duration::from_secs(5),
        |input| {
            let text = String::from_utf8_lossy(input);
            for name in &names {
                let out = highlighter.highlight(None, Some(name), &text);
                let dom = scraper::Html::parse_fragment(out.html());
                for node in dom.tree.nodes() {
                    if let Some(element) = node.value().as_element() {
                        assert!(
                            matches!(element.name(), "span" | "html" | "body"),
                            "{name}: <{}> in highlighted output",
                            element.name()
                        );
                        assert!(
                            element.attrs().all(|(a, _)| a == "class"),
                            "{name}: attribute in output"
                        );
                    }
                }
            }
        },
    );
}
