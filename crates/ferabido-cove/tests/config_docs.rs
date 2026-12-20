//! `docs/config.md` is generated from the settings table; this test fails when the file drifts.
//! `COVE_DEV_UPDATE_DOCS=1` rewrites the file instead.

use std::path::PathBuf;

#[test]
fn config_md_is_up_to_date() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/config.md");
    let expected = ferabido_cove::config::docs_markdown();
    if std::env::var_os("COVE_DEV_UPDATE_DOCS").is_some_and(|v| v == "1") {
        std::fs::write(&path, &expected).expect("write docs/config.md");
        return;
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "docs/config.md is out of date; run `COVE_DEV_UPDATE_DOCS=1 cargo test -p ferabido-cove --test config_docs`"
    );
}
