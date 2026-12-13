//! Render a Markdown file to stdout: `cargo run -p cove-markup --example render_markdown -- FILE [comment]`.

#![allow(clippy::print_stdout)]

use cove_markup::{MarkdownRenderer, RenderContext, RepoLinks};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("a file");
    let markdown = std::fs::read_to_string(path).expect("readable UTF-8 file");
    let context = if args.next().as_deref() == Some("comment") {
        RenderContext::comment()
    } else {
        RenderContext::document(RepoLinks {
            blob_base: "/alice/app/blob/main".into(),
            tree_base: "/alice/app/tree/main".into(),
            raw_base: "/alice/app/raw/main".into(),
            dir: "docs".into(),
        })
    };
    let out = MarkdownRenderer::default().render(None, &markdown, &context);
    println!("{}", out.html());
}
