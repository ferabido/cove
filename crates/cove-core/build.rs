//! Generates the table of the mail catalogues from `locales/mail/` (see `build/locales.rs`).
//!
//! No child processes, no network: only the files of this crate are read.

include!("build/locales.rs");

fn main() {
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo::rerun-if-changed=build/locales.rs");
    generate_locales(
        &manifest.join("locales/mail"),
        "mail_locales.rs",
        "crate::text::Source",
    );
}
