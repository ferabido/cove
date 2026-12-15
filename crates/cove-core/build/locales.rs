// Shared by the build scripts of `cove-core` (mail catalogues) and `cove-web` (page catalogues): turns the
// files of a locale directory into a table of sources, so that adding a language or a form of address is
// adding a file and nothing else.
//
//   <lang>.toml          the catalogue of a language (`en.toml`, `de.toml`)
//   <lang>.<form>.toml   a form of that language (`de.formal.toml`, `de.informal.toml`): only the texts
//                        that differ between the forms
//
// Writes `$OUT_DIR/<out_name>` with `pub(crate) static SOURCES: &[Source]`; `source_path` is the path of
// the `Source` type in the including crate. Emits `rerun-if-changed` for the directory.

fn generate_locales(dir: &std::path::Path, out_name: &str, source_path: &str) {
    use std::fmt::Write as _;

    println!("cargo::rerun-if-changed={}", dir.display());
    let mut entries: Vec<(String, Option<String>, std::path::PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display())) {
        let path = entry.expect("directory entry").path();
        if path.extension().is_none_or(|e| e != "toml") {
            continue;
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).expect("file name").to_owned();
        let valid = |part: &str| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        };
        let mut parts = stem.split('.');
        let (lang, form) = (parts.next().unwrap_or(""), parts.next());
        assert!(
            valid(lang) && form.is_none_or(valid) && parts.next().is_none(),
            "{}: a locale file is `<lang>.toml` or `<lang>.<form>.toml` in lowercase letters",
            path.display()
        );
        entries.push((lang.to_owned(), form.map(str::to_owned), path));
    }
    entries.sort();
    let mut table = String::from("pub(crate) static SOURCES: &[");
    table.push_str(source_path);
    table.push_str("] = &[\n");
    for (lang, form, path) in &entries {
        let form = form.as_ref().map_or("None".to_owned(), |f| format!("Some({f:?})"));
        writeln!(
            table,
            "    {source_path} {{ lang: {lang:?}, form: {form}, text: include_str!({:?}) }},",
            path.display().to_string()
        )
        .expect("write to string");
    }
    table.push_str("];\n");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out_dir.join(out_name), table).expect("write the locale table");
}
