//! Highlight a file and print the time taken: `cargo run --release -p cove-markup --example highlight_file
//! -- path/to/file.rs`. Used for the numbers in ADR 0009; not part of CI.

#![allow(clippy::print_stdout)]

use std::time::Instant;

use cove_markup::Highlighter;

fn main() {
    let highlighter = Highlighter::default();
    for path in std::env::args().skip(1) {
        let content = std::fs::read_to_string(&path).expect("readable UTF-8 file");
        // The first call also loads the grammar; the second is the steady state.
        for round in ["cold", "warm"] {
            let started = Instant::now();
            let out = highlighter.highlight(None, Some(&path), &content);
            println!(
                "{path} {round}: {} B -> {} B html in {:?} (fallback: {:?})",
                content.len(),
                out.html().len(),
                started.elapsed(),
                out.fallback()
            );
        }
    }
}
