//! Markdown rendering and sanitizing: feature cases, the repository link rewriting, the caches, and a
//! corpus of known XSS vectors that must come out harmless in every mode.

use std::sync::Arc;

use cove_markup::{MarkdownRenderer, RenderContext, RepoLinks, link_references};
use scraper::Html;

fn repo() -> RepoLinks {
    RepoLinks {
        blob_base: "/alice/app/blob/main".into(),
        tree_base: "/alice/app/tree/main".into(),
        raw_base: "/alice/app/raw/main".into(),
        dir: "docs".into(),
    }
}

fn document(markdown: &str) -> String {
    MarkdownRenderer::default()
        .render(None, markdown, &RenderContext::document(repo()))
        .html()
        .to_string()
}

fn comment(markdown: &str) -> String {
    MarkdownRenderer::default()
        .render(None, markdown, &RenderContext::comment())
        .html()
        .to_string()
}

/// Elements that must never survive.
const FORBIDDEN_ELEMENTS: &[&str] = &[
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
fn url_is_harmless(url: &str) -> bool {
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
fn assert_harmless(html: &str, what: &str) {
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
    // Nothing that looks like the start of a tag can be left in text as markup: re-parsing finds no
    // element the list above would have caught, which the loop did. Raw `javascript:` must not appear in
    // an attribute either:
    let lower = html.to_ascii_lowercase();
    for needle in [
        "=\"javascript:",
        "='javascript:",
        "=javascript:",
        "=\"vbscript:",
        "=\"data:",
        "=\"file:",
    ] {
        assert!(!lower.contains(needle), "{what}: {needle} in {html}");
    }
}

/// Known vectors, as Markdown text. Each is rendered in document and comment mode and must be harmless.
const XSS_VECTORS: &[&str] = &[
    // javascript: and friends in Markdown links
    "[x](javascript:alert(1))",
    "[x](JaVaScRiPt:alert(1))",
    "[x](  javascript:alert(1))",
    "[x](&#106;avascript:alert(1))",
    "[x](&#x6A;avascript:alert(1))",
    "[x](java&#9;script:alert(1))",
    "[x](java%0ascript:alert(1))",
    "[x](vbscript:msgbox(1))",
    "[x](file:///etc/passwd)",
    "[x][r]\n\n[r]: javascript:alert(1)",
    "<javascript:alert(1)>",
    "[x](http://a \"t\" onmouseover=\"alert(1)\")",
    "[x](http://a \"\\\" onmouseover=\\\"alert(1)\")",
    // data: URLs
    "[x](data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==)",
    "![x](data:image/svg+xml;base64,PHN2ZyBvbmxvYWQ9YWxlcnQoMSk+)",
    "<img src=\"data:image/svg+xml,<svg onload=alert(1)>\">",
    "<a href=\"data:text/html,<script>alert(1)</script>\">x</a>",
    // raw HTML: script and other active elements
    "<script>alert(1)</script>",
    "<SCRIPT SRC=//evil.example/x.js></SCRIPT>",
    "<scr<script>ipt>alert(1)</scr</script>ipt>",
    "<iframe src=\"javascript:alert(1)\"></iframe>",
    "<iframe srcdoc=\"<script>alert(1)</script>\"></iframe>",
    "<object data=\"javascript:alert(1)\"></object>",
    "<embed src=\"javascript:alert(1)\">",
    "<style>@import 'http://evil.example/x.css'; body{display:none}</style>",
    "<link rel=\"stylesheet\" href=\"http://evil.example/x.css\">",
    "<meta http-equiv=\"refresh\" content=\"0;url=javascript:alert(1)\">",
    "<base href=\"http://evil.example/\">",
    "<form action=\"javascript:alert(1)\"><input type=\"submit\"></form>",
    "<form><button formaction=\"javascript:alert(1)\">x</button></form>",
    "<textarea><script>alert(1)</script></textarea>",
    "<video><source onerror=\"alert(1)\"></video>",
    "<audio src=x onerror=alert(1)>",
    "<body onload=alert(1)>",
    "<template><script>alert(1)</script></template>",
    "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\">",
    // event handlers
    "<img src=x onerror=alert(1)>",
    "<img src=x onerror=\"alert(1)\" alt=\"x\">",
    "<IMG SRC=x ONERROR=alert(1)>",
    "<img/src=x/onerror=alert(1)>",
    "<p onclick=\"alert(1)\">click</p>",
    "<div onmouseover=alert(1)>x</div>",
    "<details open ontoggle=alert(1)><summary>x</summary></details>",
    "<a href=\"https://example.com\" onclick=\"alert(1)\">x</a>",
    "<input type=\"text\" onfocus=\"alert(1)\" autofocus>",
    "<marquee onstart=alert(1)>x</marquee>",
    // svg and math
    "<svg onload=alert(1)>",
    "<svg><script>alert(1)</script></svg>",
    "<svg><a xlink:href=\"javascript:alert(1)\"><text>x</text></a></svg>",
    "<svg><animate onbegin=alert(1) attributeName=x dur=1s>",
    "<svg><foreignObject><iframe src=\"javascript:alert(1)\"></iframe></foreignObject></svg>",
    "<math><mi xlink:href=\"javascript:alert(1)\">x</mi></math>",
    "<math><mtext><table><mglyph><style><!--</style><img title=\"--&gt;&lt;img src=1 onerror=alert(1)&gt;\">",
    "<svg></p><style><a id=\"</style><img src=1 onerror=alert(1)>\">",
    "<form><math><mtext></form><form><mglyph><style></math><img src onerror=alert(1)>",
    "<math><annotation-xml encoding=\"text/html\"><script>alert(1)</script></annotation-xml></math>",
    // style attributes
    "<p style=\"position:fixed;top:0;left:0;width:100%;height:100%\">cover</p>",
    "<div style=\"background:url(javascript:alert(1))\">x</div>",
    "<span style=\"expression(alert(1))\">x</span>",
    "<img src=\"https://example.com/x.png\" style=\"width:expression(alert(1))\">",
    // attribute and tag breakouts
    "<img src=\"x\" alt=\"\"><script>alert(1)</script>\">",
    "<a href=\"x\" title='\"><script>alert(1)</script>'>x</a>",
    "<img src=\"x\" alt=\"unclosed",
    "<a href=\"https://example.com\"\">x</a>",
    "![\"><script>alert(1)</script>](x.png)",
    "![a](x.png \"\"><script>alert(1)</script>\")",
    "```\"><script>alert(1)</script>\ncode\n```",
    "```html\n<script>alert(1)</script>\n```",
    "# <script>alert(1)</script>",
    "# <img src=x onerror=alert(1)>",
    "| <img src=x onerror=alert(1)> |\n|---|\n| <script>alert(1)</script> |",
    "- [ ] <img src=x onerror=alert(1)>",
    "> [!NOTE]\n> <script>alert(1)</script>",
    "text[^a]\n\n[^a]: <img src=x onerror=alert(1)>",
    "<div><p><b><i>unclosed <script>alert(1)",
    "\u{0}<script>alert(1)</script>",
    "<a href=\"java\u{0}script:alert(1)\">x</a>",
    "<a href=\"&#x6A;&#x61;&#x76;&#x61;&#x73;&#x63;&#x72;&#x69;&#x70;&#x74;&#x3A;alert(1)\">x</a>",
    "<a href=\" \u{1}javascript:alert(1)\">x</a>",
    // DOM clobbering and class spoofing
    "<a id=\"login\" name=\"login\">x</a>",
    "<img name=\"body\" src=\"x.png\">",
    "<form id=\"x\"><input name=\"attributes\"></form>",
    "<div class=\"btn btn-primary navbar\">fake ui</div>",
    "<div id=\"user-content-x\" class=\"markdown-alert hl-evil language-x y z\">x</div>",
    "<input type=\"password\" name=\"p\">",
    "<input type=\"text\" value=\"x\" formaction=\"javascript:alert(1)\">",
];

#[test]
fn xss_corpus_is_harmless_in_every_mode() {
    let renderer = MarkdownRenderer::default();
    let contexts = [
        ("document", RenderContext::document(repo())),
        ("standalone", RenderContext::standalone_document()),
        ("comment", RenderContext::comment()),
    ];
    for vector in XSS_VECTORS {
        for (mode, context) in &contexts {
            let out = renderer.render(None, vector, context);
            assert_harmless(out.html(), &format!("{mode}: {vector:?}"));
            // Also what an embedding makes of it: wrapped in a table cell and a link.
            assert_harmless(
                &format!("<td>{}</td>", out.html()),
                &format!("{mode} in td: {vector:?}"),
            );
        }
    }
    // The harness is not blind: it rejects an unsafe output.
    for bad in [
        "<script>x</script>",
        "<img src=x onerror=y>",
        "<a href=\"javascript:x\">a</a>",
        "<p style=\"x\">a</p>",
        "<svg></svg>",
        "<a id=\"x\">a</a>",
        "<div class=\"btn\">a</div>",
    ] {
        assert!(
            std::panic::catch_unwind(|| assert_harmless(bad, "planted")).is_err(),
            "not caught: {bad}"
        );
    }
}

#[test]
fn xss_specifics() {
    // javascript: links lose their href but keep their text.
    let out = comment("[click](javascript:alert(1))");
    assert!(out.contains(">click</a>") || out.contains("click"), "{out}");
    assert!(!out.contains("javascript"), "{out}");
    // Raw event handlers are dropped, the harmless attributes stay.
    let out = comment("<img src=\"https://example.com/a.png\" width=\"20\" onerror=\"alert(1)\" alt=\"a\">");
    assert!(
        out.contains("width=\"20\"") && out.contains("alt=\"a\"") && !out.contains("onerror"),
        "{out}"
    );
    // The script element and its content vanish.
    let out = comment("a<script>alert(1)</script>b");
    assert!(
        !out.contains("alert") && out.contains('a') && out.contains('b'),
        "{out}"
    );
    let out = comment("<style>body{display:none}</style>text");
    assert!(!out.contains("display") && out.contains("text"), "{out}");
    // Code shows markup as text, escaped.
    let out = comment("```html\n<script>alert(1)</script>\n```");
    assert!(out.contains("&lt;") && !out.contains("<script"), "{out}");
    let out = comment("`<img src=x onerror=alert(1)>`");
    assert!(
        out.contains("<code>&lt;img src=x onerror=alert(1)&gt;</code>"),
        "{out}"
    );
    // External links get rel, never target.
    let out = comment("[a](https://example.com) <a href=\"https://example.org\" target=\"_blank\">b</a>");
    assert_eq!(
        out.matches("rel=\"noopener noreferrer nofollow\"").count(),
        2,
        "{out}"
    );
    assert!(!out.contains("target"), "{out}");
    // ids are prefixed, so a document cannot clobber the page's.
    let out = comment("<a id=\"login\">x</a>");
    assert!(out.contains("id=\"user-content-login\""), "{out}");
    // Only the checkbox of a task list is an input.
    let out = comment("<input type=\"text\" value=\"x\">");
    assert!(
        out.contains("type=\"checkbox\"") && !out.contains("value"),
        "{out}"
    );
    // Foreign classes go, ours stay.
    let out = comment("<div class=\"btn markdown-alert\">x</div>");
    assert!(out.contains("class=\"markdown-alert\""), "{out}");
}

#[test]
fn github_flavoured_extensions() {
    let out = comment("| a | b |\n|---|--:|\n| 1 | 2 |");
    assert!(
        out.contains("<table>") && out.contains("<th") && out.contains("align=\"right\""),
        "{out}"
    );

    let out = comment("- [x] done\n- [ ] open");
    assert!(
        out.contains("<input type=\"checkbox\" checked=\"\" disabled=\"\">"),
        "{out}"
    );
    assert_eq!(out.matches("<input").count(), 2, "{out}");

    let out = comment("~~gone~~ and ~~~also~~~");
    assert!(out.contains("<del>gone</del>"), "{out}");

    let out = comment("see https://example.com/a?b=1 and www.example.org.");
    assert!(out.contains("<a href=\"https://example.com/a?b=1\""), "{out}");
    assert!(out.contains("href=\"http://www.example.org\""), "{out}");

    let out = comment("text[^n]\n\n[^n]: the note");
    assert!(
        out.contains("class=\"footnote-ref\"") && out.contains("data-footnotes"),
        "{out}"
    );
    assert!(
        out.contains("href=\"#user-content-fn-n\"") && out.contains("id=\"user-content-fn-n\""),
        "{out}"
    );
    assert!(out.contains("id=\"user-content-fnref-n\""), "{out}");

    let out = comment("> [!WARNING]\n> careful");
    assert!(
        out.contains("class=\"markdown-alert markdown-alert-warning\""),
        "{out}"
    );
    assert!(out.contains("class=\"markdown-alert-title\""), "{out}");

    let out = comment("I :heart: it :+1: :not_a_code:");
    assert!(
        out.contains('\u{2764}') && out.contains('\u{1F44D}') && out.contains(":not_a_code:"),
        "{out}"
    );
}

#[test]
fn raw_html_that_readmes_use_is_kept() {
    let out = document(
        "<p align=\"center\"><img src=\"logo.png\" width=\"120\" alt=\"logo\"></p>\n\n<details><summary>More</summary>\n\nhidden *text*\n\n</details>\n\nline<br>break <kbd>Ctrl</kbd> H<sub>2</sub>O",
    );
    assert!(out.contains("<p align=\"center\">"), "{out}");
    assert!(
        out.contains("src=\"/alice/app/raw/main/docs/logo.png\"") && out.contains("width=\"120\""),
        "{out}"
    );
    assert!(
        out.contains("<details>") && out.contains("<summary>More</summary>") && out.contains("<em>text</em>"),
        "{out}"
    );
    assert!(
        out.contains("<br>") && out.contains("<kbd>Ctrl</kbd>") && out.contains("<sub>2</sub>"),
        "{out}"
    );
}

#[test]
fn line_breaks_follow_the_mode() {
    assert!(!document("a\nb").contains("<br"));
    assert!(comment("a\nb").contains("<br"));
}

#[test]
fn headings_get_anchors_and_a_table_of_contents() {
    let renderer = MarkdownRenderer::default();
    let rendered = renderer.render(
        None,
        "# Intro\n\n## Setup `now`\n\n### Deep\n\n## Setup `now`\n\n# Über uns\n",
        &RenderContext::standalone_document(),
    );
    let html = rendered.html();
    assert!(html.contains("<h1 id=\"user-content-intro\">"), "{html}");
    assert!(
        html.contains("<a href=\"#user-content-intro\"") && html.contains("class=\"anchor\""),
        "{html}"
    );
    let toc: Vec<(u8, &str, &str)> = rendered
        .toc()
        .iter()
        .map(|e| (e.level, e.text.as_str(), e.id.as_str()))
        .collect();
    assert_eq!(
        toc,
        [
            (1, "Intro", "user-content-intro"),
            (2, "Setup now", "user-content-setup-now"),
            (3, "Deep", "user-content-deep"),
            (2, "Setup now", "user-content-setup-now-1"),
            (1, "Über uns", "user-content-über-uns"),
        ]
    );
    // Every id of the table of contents exists in the document.
    for entry in rendered.toc() {
        assert!(
            html.contains(&format!("id=\"{}\"", entry.id)),
            "{} in {html}",
            entry.id
        );
    }
    let toc_html = rendered.toc_html().unwrap();
    assert!(
        toc_html.contains("<a href=\"#user-content-deep\">Deep</a>"),
        "{toc_html}"
    );
    assert!(toc_html.contains("md-toc-level-3"), "{toc_html}");
    // One heading is no table of contents.
    let one = renderer.render(None, "# Only", &RenderContext::comment());
    assert!(one.toc_html().is_none());
}

#[test]
fn repository_links_and_images_are_rewritten_in_documents_only() {
    let md = "[a](a.md) [b](../b.md#x) [c](/LICENSE) [d](sub/) [e](https://example.com/x.md) [f](#top) [g](mailto:a@b.c)\n\n![i](img/i.png) ![j](https://example.com/j.png)";
    let out = document(md);
    for expected in [
        "href=\"/alice/app/blob/main/docs/a.md\"",
        "href=\"/alice/app/blob/main/b.md#x\"",
        "href=\"/alice/app/blob/main/LICENSE\"",
        "href=\"/alice/app/tree/main/docs/sub/\"",
        "href=\"https://example.com/x.md\"",
        "href=\"#user-content-top\"",
        "href=\"mailto:a@b.c\"",
        "src=\"/alice/app/raw/main/docs/img/i.png\"",
        "src=\"https://example.com/j.png\"",
    ] {
        assert!(out.contains(expected), "{expected} in {out}");
    }
    // Comments (issues): no rewriting.
    let out = comment(md);
    assert!(
        out.contains("href=\"a.md\"") && out.contains("src=\"img/i.png\""),
        "{out}"
    );
    assert!(!out.contains("/alice/app"), "{out}");
    // Escaping the repository is not possible.
    let out = document("[x](../../../../../../etc/passwd)");
    assert!(out.contains("href=\"/alice/app/blob/main/etc/passwd\""), "{out}");
}

#[test]
fn code_blocks_are_highlighted_or_plain() {
    let out = comment(
        "```rust\nfn main() { let x = 1; }\n```\n\n```nosuchlang\n<b>\n```\n\n```\nplain & <text>\n```",
    );
    assert!(
        out.contains("<code class=\"language-rust\"><span class=\"hl-keyword\">fn</span>"),
        "{out}"
    );
    assert!(
        out.contains("<code class=\"language-nosuchlang\">&lt;b&gt;\n</code>"),
        "{out}"
    );
    assert!(
        out.contains("<pre><code>plain &amp; &lt;text&gt;\n</code></pre>"),
        "{out}"
    );
    // Aliases.
    let out = comment("```py\ndef f(): pass\n```\n```sh\necho \"x\"\n```");
    assert!(out.contains("<span class=\"hl-keyword\">"), "{out}");
    assert!(out.contains("hl-string"), "{out}");
}

#[test]
fn oversized_documents_are_shown_plain() {
    let renderer = MarkdownRenderer::new(Arc::new(Default::default()), 64, 1 << 20);
    let out = renderer.render(
        None,
        &"# <b>big</b> & more\n".repeat(10),
        &RenderContext::comment(),
    );
    assert!(
        out.html()
            .starts_with("<pre class=\"md-plain\"># &lt;b&gt;big&lt;/b&gt;"),
        "{}",
        out.html()
    );
    assert!(out.toc().is_empty());
    assert_harmless(out.html(), "plain");
}

#[test]
fn the_cache_keys_on_content_id_and_context() {
    let renderer = MarkdownRenderer::default();
    let doc = RenderContext::document(repo());
    let a = renderer.render(Some("blob1"), "[x](a.md)", &doc);
    let b = renderer.render(Some("blob1"), "[x](a.md)", &doc);
    assert!(Arc::ptr_eq(&a, &b));
    // Another context is another entry.
    let c = renderer.render(Some("blob1"), "[x](a.md)", &RenderContext::comment());
    assert!(!Arc::ptr_eq(&a, &c));
    let mut other = repo();
    other.dir = "other".into();
    let d = renderer.render(Some("blob1"), "[x](a.md)", &RenderContext::document(other));
    assert!(!Arc::ptr_eq(&a, &d));
    assert!(d.html().contains("/other/a.md"), "{}", d.html());
    // Another id is another entry; no id is never cached.
    let e = renderer.render(Some("blob2"), "[x](a.md)", &doc);
    assert!(!Arc::ptr_eq(&a, &e));
    let f = renderer.render(None, "[x](a.md)", &doc);
    let g = renderer.render(None, "[x](a.md)", &doc);
    assert!(!Arc::ptr_eq(&f, &g));
}

#[test]
fn references_are_linked_after_sanitizing_and_outside_code() {
    let rendered = MarkdownRenderer::default().render(
        None,
        "Thanks @alice, fixes #42 (see `#43` and @bob).\n\n```\n#44 @carol\n```\n\n[#45](https://example.com) mail a@b.example",
        &RenderContext::comment(),
    );
    let linked = link_references(rendered.html(), |reference| match reference {
        cove_markup::Reference::Mention(name) => {
            Some(format!("<a class=\"mention\" href=\"/{name}\">@{name}</a>"))
        }
        cove_markup::Reference::Issue(number) => Some(format!("<a href=\"/issues/{number}\">#{number}</a>")),
        _ => None,
    });
    assert!(
        linked.contains("<a class=\"mention\" href=\"/alice\">@alice</a>,"),
        "{linked}"
    );
    assert!(linked.contains("<a href=\"/issues/42\">#42</a>"), "{linked}");
    assert!(
        linked.contains("<a class=\"mention\" href=\"/bob\">@bob</a>)"),
        "{linked}"
    );
    assert!(linked.contains("<code>#43</code>"), "{linked}");
    assert!(linked.contains("#44 @carol"), "{linked}");
    assert!(
        !linked.contains("/issues/44") && !linked.contains("/issues/45") && !linked.contains("/carol"),
        "{linked}"
    );
    assert!(linked.contains("a@b.example"), "{linked}");
    // A mention in a hostile document cannot break out: the hook only sees plain names.
    let hostile = comment("@<script>alert(1)</script> #<b>1</b> @\"x\"");
    let linked = link_references(&hostile, |r| {
        let cove_markup::Reference::Mention(name) = r else {
            return None;
        };
        assert!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{name}"
        );
        Some(format!("<a href=\"/{name}\">{name}</a>"))
    });
    assert_harmless(&linked, "hostile mention");
}
