//! The highlighting budget: a megabyte of source highlights within the default budget, and the fallbacks
//! show plain, escaped text.

use std::time::{Duration, Instant};

use cove_markup::{Fallback, Highlighter, Language, Limits};

/// About one megabyte of Rust, built from a repeated realistic module.
fn one_megabyte_of_rust() -> String {
    let unit = r#"
/// A documented function with <generic> & "quoted" text.
pub fn lookup<'a>(map: &'a std::collections::HashMap<String, Vec<u32>>, key: &str) -> Option<&'a [u32]> {
    // Look the key up; fall back to a default when it is missing.
    let value = map.get(key)?;
    if value.is_empty() { return None; }
    match value.len() {
        0 => None,
        1..=9 => Some(&value[..]),
        n => { let _ = n * 0x1F + 3; Some(&value[..n.min(100)]) }
    }
}

#[derive(Debug, Clone)]
struct Item { id: u64, name: String, tags: Vec<String> }
"#;
    let mut source = String::new();
    while source.len() < 1_000_000 {
        source.push_str(unit);
    }
    source
}

#[test]
fn a_megabyte_highlights_within_the_budget() {
    let source = one_megabyte_of_rust();
    assert!(source.len() >= 1_000_000);
    let highlighter = Highlighter::default();
    let started = Instant::now();
    let out = highlighter.highlight(None, Some("big.rs"), &source);
    let took = started.elapsed();
    assert!(out.is_highlighted(), "fallback: {:?}", out.fallback());
    assert_eq!(out.language(), Some(Language::Rust));
    assert!(took < highlighter.limits().budget, "took {took:?}");
    assert_eq!(out.lines().count(), source.lines().count());
}

#[test]
fn too_large_content_is_shown_plain() {
    let limits = Limits {
        max_bytes: 100,
        budget: Duration::from_secs(5),
    };
    let highlighter = Highlighter::new(limits, 1 << 20);
    let source = "fn main() { let s = \"<b>\"; }\n".repeat(10);
    let out = highlighter.highlight(None, Some("a.rs"), &source);
    assert_eq!(out.fallback(), Some(Fallback::TooLarge));
    assert!(!out.html().contains("<span"));
    assert!(out.html().contains("&lt;b&gt;"));
    assert_eq!(out.language(), Some(Language::Rust));
}

#[test]
fn a_spent_budget_falls_back_to_plain_text_and_is_not_cached() {
    let limits = Limits {
        max_bytes: 10 << 20,
        budget: Duration::ZERO,
    };
    let highlighter = Highlighter::new(limits, 1 << 20);
    let source = one_megabyte_of_rust();
    let out = highlighter.highlight(Some("blob"), Some("big.rs"), &source);
    assert_eq!(out.fallback(), Some(Fallback::Timeout));
    assert!(!out.html().contains("<span"));
    assert_eq!(out.lines().count(), source.lines().count());
    // A timeout is not remembered.
    let again = highlighter.highlight(Some("blob"), Some("big.rs"), &source);
    assert!(!std::sync::Arc::ptr_eq(&out, &again));
}

#[test]
fn unknown_languages_are_plain_and_escaped() {
    let highlighter = Highlighter::default();
    let out = highlighter.highlight(Some("x"), Some("notes.txt"), "a <b> & \"c\"\nline 2\n");
    assert_eq!(out.fallback(), Some(Fallback::UnknownLanguage));
    assert_eq!(out.language(), None);
    assert_eq!(out.html(), "a &lt;b&gt; &amp; &quot;c&quot;\nline 2\n");
}

#[test]
fn broken_code_still_renders_escaped() {
    let highlighter = Highlighter::default();
    let out = highlighter.highlight(
        None,
        Some("x.rs"),
        "fn ((( <script>alert(1)</script> {{{\n\u{0}\u{1}",
    );
    assert!(out.is_highlighted());
    assert!(!out.html().contains("<script>"));
    // Empty input.
    let empty = highlighter.highlight(None, Some("x.rs"), "");
    assert_eq!(empty.html(), "");
}

/// Found by the fuzz target (E20.9): the tree-sitter YAML scanner cannot keep the state of more than about
/// 250 block levels (its 1024-byte serialisation buffer overflows: abort with assertions, a crash
/// without). Deeply nested YAML is shown plain; ordinary nesting is highlighted.
#[test]
fn deeply_nested_yaml_is_shown_plain_instead_of_crashing_the_scanner() {
    let highlighter = Highlighter::default();
    let shapes = [
        "- ".repeat(300) + "x\n",
        "? ".repeat(300) + "x\n",
        (0..300)
            .map(|i| format!("{}k:\n", " ".repeat(i)))
            .collect::<String>(),
        "- ".repeat(2000) + "x\n",
        // Indicators after other text still open levels for the scanner (found by the fuzzer).
        "- - z&s".to_string() + &"- ".repeat(320) + "\n",
        "- - - [^1]".to_string() + &"- ".repeat(320) + "\n",
    ];
    for shape in shapes {
        let out = highlighter.highlight(None, Some("deep.yaml"), &shape);
        assert_eq!(out.fallback(), Some(Fallback::TooDeep));
        assert_eq!(out.lines().count(), shape.lines().count());
    }
    let ordinary = "a:\n  - b: 1\n    c:\n      - d\n".repeat(50);
    let out = highlighter.highlight(None, Some("ok.yaml"), &ordinary);
    assert!(out.is_highlighted(), "fallback: {:?}", out.fallback());
}
