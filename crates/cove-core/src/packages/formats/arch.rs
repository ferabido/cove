//! Arch Linux (E23.13): a pacman repository under `/api/packages/{owner}/arch/{repository}` with Gitea's URL
//! layout. A package (`*.pkg.tar.zst`, `.xz`, `.gz` or plain) is uploaded with `PUT /arch/{repository}`;
//! pacman reads `{repository}/{architecture}/{name}.db` and `.files` (any file name ending in `.db`,
//! `.db.tar.gz`, `.files` or `.files.tar.gz`, so the section name in `pacman.conf` is free) and the package
//! files next to them. `DELETE /arch/{repository}/{name}/{version}/{architecture}` removes a package.
//!
//! A package is `pkgname`, a version is `pkgver` (with the release, `1.0-1`), the file is
//! `{name}-{version}-{arch}.pkg.tar{.zst|.xz|.gz}` with the composite key `{repository}/{arch}`. The `desc`
//! fields and the file list of the package (from `.PKGINFO` and the archive) are file properties, so the
//! database is built without opening a package. `any` packages show in the database of every architecture;
//! the database lists the newest version of each package, as `repo-add` keeps it.
//!
//! The database and the packages are not signed: `pacman.conf` needs `SigLevel = Never` (or `Optional
//! TrustAll`) for the repository; `repository.key` and `*.sig` answer 404.

use std::io::Read;

use serde_json::{Value, json};

use super::util::{Limited, compare_versions, gzip, hex};
use super::{Put, Registry, Ver, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::Existing;
use crate::packages::{FileDownload, PackageType};

const DESC: &str = "arch.desc";
const FILES: &str = "arch.files";
/// The most entries of the file list kept per package.
const MAX_FILES: usize = 50_000;
/// The most bytes of an xz package that are unpacked (xz is not streamed).
const MAX_XZ: usize = 1 << 30;

fn token_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

fn version_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b':' | b'~'))
}

/// What the `.PKGINFO` and the member list of a package give.
struct Parsed {
    info: Vec<(String, String)>,
    files: Vec<String>,
}

fn read_tar(reader: impl Read) -> Option<Parsed> {
    let mut archive = tar::Archive::new(reader);
    let mut info = None;
    let mut files = Vec::new();
    for (index, entry) in archive.entries().ok()?.enumerate() {
        if index > 2_000_000 {
            return None;
        }
        let mut entry = entry.ok()?;
        let path = entry.path().ok()?.to_string_lossy().into_owned();
        let path = path.trim_start_matches("./").to_owned();
        if path == ".PKGINFO" {
            let mut text = String::new();
            entry.by_ref().take(1 << 20).read_to_string(&mut text).ok()?;
            info = Some(
                text.lines()
                    .filter(|l| !l.starts_with('#'))
                    .filter_map(|l| l.split_once(" = "))
                    .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                    .collect::<Vec<_>>(),
            );
        } else if !path.is_empty() && !path.starts_with('.') && files.len() < MAX_FILES {
            files.push(path);
        }
    }
    Some(Parsed { info: info?, files })
}

/// The compression of a package by its magic bytes: the extension of the file name.
fn compression(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Some(".zst")
    } else if data.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        Some(".xz")
    } else if data.starts_with(&[0x1f, 0x8b]) {
        Some(".gz")
    } else if data.len() > 262 && &data[257..262] == b"ustar" {
        Some("")
    } else {
        None
    }
}

fn read_package(data: &[u8], ext: &str) -> Option<Parsed> {
    match ext {
        ".zst" => read_tar(zstd::stream::read::Decoder::new(data).ok()?),
        ".gz" => read_tar(flate2::read::MultiGzDecoder::new(data)),
        ".xz" => {
            let mut out = Limited {
                out: Vec::new(),
                limit: MAX_XZ,
            };
            lzma_rs::xz_decompress(&mut std::io::BufReader::new(data), &mut out).ok()?;
            read_tar(&out.out[..])
        }
        _ => read_tar(data),
    }
}

fn values(info: &[(String, String)], key: &str) -> Vec<String> {
    info.iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .collect()
}

fn first<'a>(info: &'a [(String, String)], key: &str) -> Option<&'a str> {
    info.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

/// The package file name: `{name}-{version}-{arch}.pkg.tar{ext}`.
pub fn package_filename(name: &str, version: &str, arch: &str, ext: &str) -> String {
    format!("{name}-{version}-{arch}.pkg.tar{ext}")
}

/// Stores a package in a repository: the body of `PUT /arch/{repository}`.
///
/// Errors: `Invalid` (`repository`, `package`, `pkgname`, `pkgver`, `arch`), `Conflict` for a file that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    repository: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Arch, owner);
    let resolved = reg.writer().await?;
    if !token_ok(repository) {
        return Err(invalid("repository"));
    }
    let ext = compression(body).ok_or_else(|| invalid("package"))?;
    let parsed = read_package(body, ext).ok_or_else(|| invalid("package"))?;
    let info = &parsed.info;
    let name = first(info, "pkgname")
        .filter(|n| token_ok(n))
        .ok_or_else(|| invalid("pkgname"))?;
    let version = first(info, "pkgver")
        .filter(|v| version_ok(v))
        .ok_or_else(|| invalid("pkgver"))?;
    let arch = first(info, "arch")
        .filter(|a| token_ok(a))
        .ok_or_else(|| invalid("arch"))?;
    let filename = package_filename(name, version, arch, ext);
    let key = format!("{repository}/{arch}");

    use md5::Digest;
    let md5 = hex(&md5::Md5::digest(body));
    let sha256 = hex(&sha2::Sha256::digest(body));
    let mut desc = serde_json::Map::new();
    desc.insert("FILENAME".into(), json!([filename]));
    desc.insert("NAME".into(), json!([name]));
    if let Some(base) = first(info, "pkgbase") {
        desc.insert("BASE".into(), json!([base]));
    }
    desc.insert("VERSION".into(), json!([version]));
    if let Some(text) = first(info, "pkgdesc") {
        desc.insert("DESC".into(), json!([text]));
    }
    desc.insert("GROUPS".into(), json!(values(info, "group")));
    desc.insert("CSIZE".into(), json!([body.len().to_string()]));
    if let Some(size) = first(info, "size") {
        desc.insert("ISIZE".into(), json!([size]));
    }
    desc.insert("MD5SUM".into(), json!([md5]));
    desc.insert("SHA256SUM".into(), json!([sha256]));
    if let Some(url) = first(info, "url") {
        desc.insert("URL".into(), json!([url]));
    }
    desc.insert("LICENSE".into(), json!(values(info, "license")));
    desc.insert("ARCH".into(), json!([arch]));
    if let Some(date) = first(info, "builddate") {
        desc.insert("BUILDDATE".into(), json!([date]));
    }
    if let Some(packager) = first(info, "packager") {
        desc.insert("PACKAGER".into(), json!([packager]));
    }
    for (field, key) in [
        ("REPLACES", "replaces"),
        ("CONFLICTS", "conflict"),
        ("PROVIDES", "provides"),
        ("DEPENDS", "depend"),
        ("OPTDEPENDS", "optdepend"),
        ("MAKEDEPENDS", "makedepend"),
        ("CHECKDEPENDS", "checkdepend"),
    ] {
        desc.insert(field.into(), json!(values(info, key)));
    }
    let metadata = json!({"description": first(info, "pkgdesc"), "base": first(info, "pkgbase")});
    let added = reg
        .put(
            &resolved,
            Put {
                package: name,
                version,
                metadata: &metadata,
                filename: &filename,
                key: &key,
                content_type: "application/zstd",
                lead: true,
                existing: Existing::Conflict,
            },
            body,
        )
        .await?;
    reg.set_file_property(added.id, DESC, &Value::Object(desc).to_string())
        .await?;
    reg.set_file_property(added.id, FILES, &json!(parsed.files).to_string())
        .await
}

/// The order of the keys in a `desc` file, as `repo-add` writes them.
const DESC_ORDER: [&str; 22] = [
    "FILENAME",
    "NAME",
    "BASE",
    "VERSION",
    "DESC",
    "GROUPS",
    "CSIZE",
    "ISIZE",
    "MD5SUM",
    "SHA256SUM",
    "URL",
    "LICENSE",
    "ARCH",
    "BUILDDATE",
    "PACKAGER",
    "REPLACES",
    "CONFLICTS",
    "PROVIDES",
    "DEPENDS",
    "OPTDEPENDS",
    "MAKEDEPENDS",
    "CHECKDEPENDS",
];

fn desc_text(desc: &serde_json::Map<String, Value>) -> String {
    let mut out = String::new();
    for key in DESC_ORDER {
        let lines: Vec<&str> = desc
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|l| !l.contains('\n'))
            .collect();
        if lines.is_empty() {
            continue;
        }
        out.push_str(&format!("%{key}%\n"));
        for line in lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn append(tar: &mut tar::Builder<Vec<u8>>, path: &str, content: Option<&[u8]>) -> Result<(), Error> {
    let mut header = tar::Header::new_gnu();
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    let _ = header.set_username("root");
    let _ = header.set_groupname("root");
    match content {
        Some(bytes) => {
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            tar.append_data(&mut header, path, bytes)
                .map_err(|_| Error::Internal)
        }
        None => {
            header.set_size(0);
            header.set_mode(0o755);
            header.set_entry_type(tar::EntryType::Directory);
            header.set_cksum();
            tar.append_data(&mut header, path, std::io::empty())
                .map_err(|_| Error::Internal)
        }
    }
}

/// Whether a file name asks for the database: `Some(false)` for `.db`, `Some(true)` for `.files`.
pub fn database_kind(filename: &str) -> Option<bool> {
    if filename.ends_with(".db") || filename.ends_with(".db.tar.gz") {
        Some(false)
    } else if filename.ends_with(".files") || filename.ends_with(".files.tar.gz") {
        Some(true)
    } else {
        None
    }
}

/// The database of a repository and architecture (`with_files`: the `.files` database), a gzip tar.
///
/// Errors: `NotFound` for a repository without packages.
pub async fn database(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    repository: &str,
    arch: &str,
    with_files: bool,
) -> Result<Vec<u8>, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Arch, owner);
    let resolved = reg.reader().await?;
    let prefix = format!("{repository}/");
    let mut vers: Vec<Ver> = reg.versions(&resolved, None).await?;
    vers.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then_with(|| compare_versions(&a.version, &b.version))
    });
    let mut any = false;
    // The newest version of each package: the last of its name in the sorted list.
    let mut chosen: Vec<(&Ver, &cove_store::packages::FileRow)> = Vec::new();
    for ver in &vers {
        for file in &ver.files {
            let Some(file_arch) = file.composite_key.strip_prefix(&prefix) else {
                continue;
            };
            any = true;
            if file_arch != arch && file_arch != "any" {
                continue;
            }
            chosen.retain(|(v, _)| v.package != ver.package);
            chosen.push((ver, file));
        }
    }
    if !any {
        return Err(Error::NotFound);
    }
    let mut tar = tar::Builder::new(Vec::new());
    for (ver, file) in chosen {
        let Some(desc) = reg
            .file_property(file.id, DESC)
            .await?
            .and_then(|v| serde_json::from_str::<serde_json::Map<String, Value>>(&v).ok())
        else {
            continue;
        };
        let dir = format!("{}-{}", ver.package, ver.version);
        append(&mut tar, &format!("{dir}/"), None)?;
        append(
            &mut tar,
            &format!("{dir}/desc"),
            Some(desc_text(&desc).as_bytes()),
        )?;
        if with_files {
            let files: Vec<String> = reg
                .file_property(file.id, FILES)
                .await?
                .and_then(|v| serde_json::from_str(&v).ok())
                .unwrap_or_default();
            let mut text = String::from("%FILES%\n");
            for path in files.iter().filter(|p| !p.contains('\n')) {
                text.push_str(path);
                text.push('\n');
            }
            append(&mut tar, &format!("{dir}/files"), Some(text.as_bytes()))?;
        }
    }
    let raw = tar.into_inner().map_err(|_| Error::Internal)?;
    Ok(gzip(&raw))
}

/// Opens `{repository}/{arch}/{file}`.
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    repository: &str,
    arch: &str,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Arch, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, None).await?;
    let lower = filename.to_lowercase();
    for key_arch in [arch, "any"] {
        let key = format!("{repository}/{key_arch}");
        if let Some(ver) = vers.iter().find(|v| v.file(&lower, &key).is_some()) {
            return reg
                .download(&resolved, &ver.package, &ver.version, filename, &key)
                .await;
        }
    }
    Err(Error::NotFound)
}

/// Deletes the package `{name}` `{version}` of an architecture from a repository.
///
/// Errors: `NotFound`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    repository: &str,
    name: &str,
    version: &str,
    arch: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Arch, owner);
    let resolved = reg.writer().await?;
    let ver = reg.version(&resolved, name, version).await?;
    let key = format!("{repository}/{arch}");
    let file = ver
        .files
        .iter()
        .find(|f| f.composite_key == key)
        .ok_or(Error::NotFound)?;
    reg.delete_file(&resolved, &ver.package, &ver.version, &file.name, &key)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_files_are_recognised() {
        assert_eq!(database_kind("admin.db"), Some(false));
        assert_eq!(database_kind("admin.db.tar.gz"), Some(false));
        assert_eq!(database_kind("admin.files"), Some(true));
        assert_eq!(database_kind("hello-1.0-1-any.pkg.tar.zst"), None);
    }

    #[test]
    fn versions_with_epoch_and_release_are_accepted() {
        assert!(version_ok("1.0-1"));
        assert!(version_ok("2:1.4.0-3"));
        assert!(!version_ok("1 0"));
        assert!(!version_ok("../x"));
    }
}
