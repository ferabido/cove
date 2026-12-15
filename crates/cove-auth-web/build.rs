//! Generates the table of the catalogues of the built-in pages from `locales/` (see
//! `cove-core/build/locales.rs`).
//!
//! No child processes, no network: only the files of this crate are read.

include!("../cove-core/build/locales.rs");

fn main() {
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo::rerun-if-changed=../cove-core/build/locales.rs");
    generate_locales(
        &manifest.join("locales"),
        "auth_locales.rs",
        "cove_core::text::Source",
    );
}
