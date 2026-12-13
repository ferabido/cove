//! Throw-away benchmark for ADR 0009. Arguments: `language=path` pairs. Build with `--features ts` or
//! `--features syn`, one engine per binary, so that the binary sizes can be compared.
#![allow(clippy::print_stdout, clippy::unwrap_used)]

use std::time::Instant;

const NAMES: &[&str] = &[
    "attribute", "comment", "constant", "constant.builtin", "constructor", "function", "function.builtin",
    "function.macro", "keyword", "label", "number", "operator", "property", "punctuation", "string",
    "string.escape", "tag", "type", "type.builtin", "variable", "variable.builtin", "variable.parameter",
    "embedded", "escape", "module", "punctuation.bracket", "punctuation.delimiter", "string.special",
];

#[cfg(feature = "ts")]
mod ts {
    use super::NAMES;
    use tree_sitter_highlight::{HighlightConfiguration, Highlighter, HtmlRenderer};
    pub struct Engine {
        langs: Vec<(&'static str, HighlightConfiguration)>,
    }
    fn cfg(name: &'static str, l: tree_sitter_language::LanguageFn, q: &str) -> (&'static str, HighlightConfiguration) {
        let mut c = HighlightConfiguration::new(l.into(), name, q, "", "").unwrap();
        c.configure(NAMES);
        (name, c)
    }
    impl Engine {
        pub fn new() -> Self {
            let langs = vec![
                cfg("rs", tree_sitter_rust::LANGUAGE, tree_sitter_rust::HIGHLIGHTS_QUERY),
                cfg("py", tree_sitter_python::LANGUAGE, tree_sitter_python::HIGHLIGHTS_QUERY),
                cfg("js", tree_sitter_javascript::LANGUAGE, tree_sitter_javascript::HIGHLIGHT_QUERY),
                cfg("json", tree_sitter_json::LANGUAGE, tree_sitter_json::HIGHLIGHTS_QUERY),
                cfg("toml", tree_sitter_toml_ng::LANGUAGE, tree_sitter_toml_ng::HIGHLIGHTS_QUERY),
                cfg("sh", tree_sitter_bash::LANGUAGE, tree_sitter_bash::HIGHLIGHT_QUERY),
                cfg("css", tree_sitter_css::LANGUAGE, tree_sitter_css::HIGHLIGHTS_QUERY),
                cfg("go", tree_sitter_go::LANGUAGE, tree_sitter_go::HIGHLIGHTS_QUERY),
                cfg("c", tree_sitter_c::LANGUAGE, tree_sitter_c::HIGHLIGHT_QUERY),
            ];
            Engine { langs }
        }
        pub fn run(&self, lang: &str, src: &str) -> usize {
            let c = &self.langs.iter().find(|l| l.0 == lang).unwrap().1;
            let mut h = Highlighter::new();
            let ev = h.highlight(c, src.as_bytes(), None, None, |_| None).unwrap();
            let mut r = HtmlRenderer::new();
            r.render(ev, src.as_bytes(), &|h, out: &mut Vec<u8>| {
                out.extend_from_slice(b"class=\"hl-");
                out.extend_from_slice(NAMES[h.0].replace('.', "-").as_bytes());
                out.push(b'"');
            })
            .unwrap();
            r.html.len()
        }
    }
}

#[cfg(feature = "syn")]
mod syn {
    use syntect::html::{ClassStyle, ClassedHTMLGenerator};
    use syntect::parsing::SyntaxSet;
    use syntect::util::LinesWithEndings;
    pub struct Engine {
        set: SyntaxSet,
    }
    impl Engine {
        pub fn new() -> Self {
            Engine { set: SyntaxSet::load_defaults_newlines() }
        }
        pub fn run(&self, lang: &str, src: &str) -> usize {
            let s = self.set.find_syntax_by_extension(lang).unwrap_or_else(|| panic!("no syntax {lang}"));
            let mut g = ClassedHTMLGenerator::new_with_class_style(s, &self.set, ClassStyle::SpacedPrefixed { prefix: "hl-" });
            for l in LinesWithEndings::from(src) {
                g.parse_html_for_line_which_includes_newline(l).unwrap();
            }
            g.finalize().len()
        }
        pub fn count(&self) -> usize {
            self.set.syntaxes().len()
        }
        pub fn has(&self, ext: &str) -> bool {
            self.set.find_syntax_by_extension(ext).is_some()
        }
    }
}

fn main() {
    let files: Vec<(&str, String)> = std::env::args().skip(1).map(|a| {
        let (lang, path) = a.split_once('=').unwrap();
        (Box::leak(lang.to_string().into_boxed_str()) as &str, path.to_string())
    }).map(|(l, p)| (l, std::fs::read_to_string(&p).unwrap())).collect();
    #[cfg(feature = "ts")]
    {
        let t = Instant::now();
        let e = ts::Engine::new();
        println!("tree-sitter: init {:?}", t.elapsed());
        for (l, s) in &files {
            let t = Instant::now();
            let n = e.run(l, s);
            println!("  {l:5} {:>8} B -> {:>8} B html in {:?}", s.len(), n, t.elapsed());
        }
    }
    #[cfg(feature = "syn")]
    {
        let t = Instant::now();
        let e = syn::Engine::new();
        println!("syntect: init {:?} ({} syntaxes)", t.elapsed(), e.count());
        let l = ["rs","py","js","ts","tsx","jsx","json","toml","yaml","yml","sh","css","go","c","cpp","java","rb","php","cs","kt","swift","md","html","sql","xml","lua","hs","scala","ex","dart","zig","vue","svelte","dockerfile","makefile","tf","proto","cmake"];
        let missing: Vec<_> = l.iter().filter(|x| !e.has(x)).collect();
        println!("  missing of {}: {:?}", l.len(), missing);
        for (l, s) in &files {
            let t = Instant::now();
            let n = e.run(l, s);
            println!("  {l:5} {:>8} B -> {:>8} B html in {:?}", s.len(), n, t.elapsed());
        }
    }
    let _ = (&files, Instant::now());
}
