//! The asset pipeline (docs/dev/web.md): every file under `assets/` is embedded into the crate with a
//! content-hash name, and text files get gzip and brotli variants compressed here, once per build.
//!
//! Writes `$OUT_DIR/assets.rs` with:
//! - `ASSETS`: one [`Asset`](crate::assets::Asset) per file, sorted by logical path;
//! - `STYLESHEETS`: the logical paths of `css/*.css` in file name order, without the gallery's own sheet (the base layout links them all);
//! - `IMPORT_MAP` and `IMPORT_MAP_CSP_HASH`: the import map of the ES modules under `js/` (bare specifiers
//!   `cove/<path>` to hashed URLs) and its `sha256-` source for the content security policy.
//!
//! The catalogue table (`$OUT_DIR/web_locales.rs`, from `locales/`) is made by the shared script
//! `cove-core/build/locales.rs`.
//!
//! No child processes, no network: only the files of this crate are read.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use base64ct::{Base64, Encoding};
use sha2::{Digest, Sha256};

/// Hex digits of the content hash in a file name (40 bits: collisions do not matter across versions of
/// one file, and the names stay short).
const HASH_LEN: usize = 10;

/// URL prefix of the assets (the router serves `/assets/{*path}`).
const PREFIX: &str = "/assets/";

include!("../cove-core/build/locales.rs");

fn main() {
    generate_locales(
        &PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR")).join("locales"),
        "web_locales.rs",
        "cove_core::text::Source",
    );
    println!("cargo::rerun-if-changed=../cove-core/build/locales.rs");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let root = manifest.join("assets");
    println!("cargo::rerun-if-changed={}", root.display());

    let mut files = Vec::new();
    walk(&root, &mut files);
    files.sort();

    let mut table = String::from("pub(crate) static ASSETS: &[Asset] = &[\n");
    let mut stylesheets = Vec::new();
    let mut modules = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let logical = logical_path(&root, file);
        let content = std::fs::read(file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        let hex = hex(&Sha256::digest(&content));
        let hash = &hex[..HASH_LEN];
        let hashed = hashed_name(&logical, hash);
        let content_type = content_type(&logical);

        let (gzip, br) = if compressible(&logical) {
            let gz = gzip(&content);
            let br = brotli(&content);
            let keep = |data: Vec<u8>, ext: &str| {
                (data.len() < content.len()).then(|| {
                    let path = out_dir.join(format!("asset-{index}.{ext}"));
                    std::fs::write(&path, data).expect("write compressed asset");
                    path
                })
            };
            (keep(gz, "gz"), keep(br, "br"))
        } else {
            (None, None)
        };
        let include = |p: &Option<PathBuf>| match p {
            Some(p) => format!("Some(include_bytes!({:?}))", p.display().to_string()),
            None => "None".to_string(),
        };
        writeln!(
            table,
            "    Asset {{ path: {logical:?}, hashed: {hashed:?}, hash: {hash:?}, content_type: {content_type:?}, \
             raw: include_bytes!({raw:?}), gzip: {gz}, br: {br} }},",
            raw = file.display().to_string(),
            gz = include(&gzip),
            br = include(&br),
        )
        .unwrap();

        if logical.starts_with("css/")
            && !logical[4..].contains('/')
            && logical.ends_with(".css")
            && logical != "css/gallery.css"
        {
            stylesheets.push(logical.clone());
        }
        if let Some(rest) = logical.strip_prefix("js/")
            && rest.ends_with(".js")
        {
            modules.push((format!("cove/{rest}"), format!("{PREFIX}{hashed}")));
        }
    }
    table.push_str("];\n\n");

    let mut import_map = String::from("{\"imports\":{");
    for (i, (specifier, url)) in modules.iter().enumerate() {
        if i > 0 {
            import_map.push(',');
        }
        write!(import_map, "\"{specifier}\":\"{url}\"").unwrap();
    }
    import_map.push_str("}}");
    let csp_hash = format!(
        "sha256-{}",
        Base64::encode_string(&Sha256::digest(import_map.as_bytes()))
    );

    writeln!(
        table,
        "pub(crate) static STYLESHEETS: &[&str] = &{stylesheets:?};"
    )
    .unwrap();
    writeln!(table, "pub(crate) const IMPORT_MAP: &str = {import_map:?};").unwrap();
    writeln!(
        table,
        "pub(crate) const IMPORT_MAP_CSP_HASH: &str = {csp_hash:?};"
    )
    .unwrap();
    std::fs::write(out_dir.join("assets.rs"), table).expect("write assets.rs");
}

/// All files below `dir`, skipping hidden ones (editor and system files).
fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("read assets directory").path();
        let hidden = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
        if hidden {
            continue;
        }
        if path.is_dir() {
            walk(&path, files);
        } else {
            files.push(path);
        }
    }
}

/// The path below `assets/` with `/` separators. Only URL-safe names are accepted, so the generated
/// table, the import map and the URLs need no escaping.
fn logical_path(root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(root).expect("below assets/");
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let logical = parts.join("/");
    let safe = logical
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'));
    assert!(
        safe,
        "asset name {logical:?}: use only ASCII letters, digits, '.', '_' and '-'"
    );
    logical
}

/// `css/base.css` with hash `abc` becomes `css/base.abc.css`; a name without extension gets `.abc`.
fn hashed_name(logical: &str, hash: &str) -> String {
    let (dir, name) = match logical.rsplit_once('/') {
        Some((d, n)) => (format!("{d}/"), n),
        None => (String::new(), logical),
    };
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{dir}{stem}.{hash}.{ext}"),
        _ => format!("{dir}{name}.{hash}"),
    }
}

fn extension(logical: &str) -> &str {
    logical.rsplit_once('.').map_or("", |(_, e)| e)
}

fn content_type(logical: &str) -> &'static str {
    match extension(logical) {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "svg" => "image/svg+xml",
        "html" => "text/html; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "txt" => "text/plain; charset=utf-8",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}

fn compressible(logical: &str) -> bool {
    matches!(
        extension(logical),
        "css" | "js" | "mjs" | "svg" | "html" | "json" | "map" | "webmanifest" | "txt" | "ico"
    )
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    enc.write_all(data).expect("gzip");
    enc.finish().expect("gzip")
}

fn brotli(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = brotli::CompressorWriter::new(&mut out, 4096, 11, 22);
        enc.write_all(data).expect("brotli");
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(s, "{b:02x}").unwrap();
    }
    s
}
