//! Every tool of the registry is called by at least one test (E03.8).
//!
//! A static check: the test sources of the workspace (`crates/*/tests/**/*.rs`, except this file) must
//! contain a call `call("<name>"`, `call_raw("<name>"` or `try_call_raw("<name>"` for every registered tool.
//! Whitespace is ignored, so calls that rustfmt wrapped count. A static check needs no ordering between test
//! binaries and no shared files; the cost is that a call in a dead branch counts too.

use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The test sources of every crate, with all whitespace removed.
fn test_sources() -> String {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates).expect("crates directory").flatten() {
        rust_files(&entry.path().join("tests"), &mut files);
    }
    let this = Path::new(file!()).file_name().unwrap().to_owned();
    let mut all = String::new();
    for file in files {
        if file.file_name() == Some(&this) {
            continue;
        }
        let text = std::fs::read_to_string(&file).expect("read a test source");
        all.extend(text.chars().filter(|c| !c.is_whitespace()));
    }
    all
}

#[test]
fn every_tool_is_called_by_a_test() {
    let sources = test_sources();
    let uncalled: Vec<&str> = cove_mcp::tools::registry()
        .tools()
        .iter()
        .map(|tool| tool.spec().name)
        .filter(|name| {
            !["call", "call_raw"]
                .iter()
                .any(|method| sources.contains(&format!("{method}(\"{name}\"")))
        })
        .collect();
    assert!(
        uncalled.is_empty(),
        "tools no test calls (add a `client.call(\"<name>\", ...)` to a test under crates/*/tests): {}",
        uncalled.join(", ")
    );
}
