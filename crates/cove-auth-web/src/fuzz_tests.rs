//! Fuzz-style target (E20.9): the redirect target after sign-in. Whatever the query says, the answer is a
//! path on this site: it starts with exactly one `/`, has no backslash or control character in it and
//! stays short. Budget: `COVE_FUZZ_SECONDS` (default 2); see `fuzz/README.md`.

#[path = "../../../fuzz/kit.rs"]
mod kit;

use std::time::Duration;

use crate::pages::safe_redirect;

#[test]
fn a_redirect_target_always_stays_on_the_site() {
    let seeds = kit::corpus(kit::corpus_dir(env!("CARGO_MANIFEST_DIR"), "redirect"));
    assert!(!seeds.is_empty());
    kit::run(
        "redirect",
        &seeds,
        &[
            b"//",
            b"/\\",
            b"\\",
            b"\t",
            b"\n",
            b"%2f",
            b"%5c",
            b"http:",
            b"@",
            b"\xe2\x80\xae",
        ],
        Duration::from_secs(1),
        |input| {
            let text = String::from_utf8_lossy(input);
            let safe = safe_redirect(Some(&text));
            assert!(safe.starts_with('/'), "{safe:?}");
            assert!(
                !safe.starts_with("//") && !safe.starts_with("/\\"),
                "{text:?} -> {safe:?}"
            );
            assert!(
                !safe.chars().any(|c| c.is_control() || c.is_whitespace()),
                "{safe:?}"
            );
            assert!(safe.len() <= 2048);
        },
    );
}
