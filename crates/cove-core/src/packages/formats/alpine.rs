//! Alpine (E23.12): an apk repository under `/api/packages/{owner}/alpine/{branch}/{repository}`. A package is
//! uploaded with `PUT /alpine/{branch}/{repository}`; clients read `{architecture}/APKINDEX.tar.gz` and
//! `{architecture}/{file}`.
//!
//! The package is read from the `.apk` (concatenated gzip streams: an optional signature, the control stream
//! with `.PKGINFO`, the data). The index fields of each package (checksum of the control stream, name,
//! version, ...) are the file property `alpine.index`. A package is its name, a version is `pkgver`, the file
//! is `{name}-{version}.apk` with the composite key `{branch}/{repository}/{arch}`; `noarch` packages show in
//! the index of every architecture.
//!
//! The index is not signed (the library makes no RSA signature for apk): clients need
//! `apk --allow-untrusted` or a repository they trust without signature checks; see `docs/dev/packages.md`.

use serde_json::{Value, json};

use super::util::{Limited, MAX_MEMBER, base64, gzip, tar_members};
use super::{Put, Registry, Ver, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::Existing;
use crate::packages::{FileDownload, PackageType};

const INDEX: &str = "alpine.index";

fn token_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn name_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// `(start, end)` of the control stream and the parsed `.PKGINFO`.
fn read_apk(data: &[u8]) -> Option<(String, Vec<(String, String)>)> {
    let mut pos = 0;
    for _ in 0..4 {
        if pos >= data.len() {
            return None;
        }
        let mut rest = &data[pos..];
        let before = rest.len();
        let mut sink = Limited {
            out: Vec::new(),
            limit: usize::try_from(MAX_MEMBER).ok()?,
        };
        let mut decoder = flate2::bufread::GzDecoder::new(&mut rest);
        // A stream too large for the limit is the data stream: the control stream came before it.
        std::io::copy(&mut decoder, &mut sink).ok()?;
        let end = pos + (before - rest.len());
        if let Some(info) =
            tar_members(&sink.out[..], |p| p == ".PKGINFO", MAX_MEMBER).and_then(|m| m.into_iter().next())
        {
            use sha1::Digest;
            let checksum = format!("Q1{}", base64(&sha1::Sha1::digest(&data[pos..end])));
            let text = String::from_utf8(info.1).ok()?;
            let fields = text
                .lines()
                .filter(|l| !l.starts_with('#'))
                .filter_map(|l| l.split_once(" = "))
                .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
                .collect();
            return Some((checksum, fields));
        }
        pos = end;
    }
    None
}

fn get<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn all(fields: &[(String, String)], key: &str) -> Vec<String> {
    fields
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .collect()
}

/// Stores an `.apk` in a branch and repository.
///
/// Errors: `Invalid` (`branch`, `repository`, `package`), `Conflict` for a file that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    branch: &str,
    repository: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Alpine, owner);
    let resolved = reg.writer().await?;
    if !token_ok(branch) {
        return Err(invalid("branch"));
    }
    if !token_ok(repository) {
        return Err(invalid("repository"));
    }
    let (checksum, info) = read_apk(body).ok_or_else(|| invalid("package"))?;
    let name = get(&info, "pkgname")
        .filter(|n| name_ok(n))
        .ok_or_else(|| invalid("pkgname"))?;
    let version = get(&info, "pkgver")
        .filter(|v| name_ok(v))
        .ok_or_else(|| invalid("pkgver"))?;
    let arch = get(&info, "arch")
        .filter(|a| token_ok(a))
        .ok_or_else(|| invalid("arch"))?;
    let key = format!("{branch}/{repository}/{arch}");
    let filename = format!("{name}-{version}.apk");
    let mut index = serde_json::Map::new();
    index.insert("C".into(), json!(checksum));
    index.insert("P".into(), json!(name));
    index.insert("V".into(), json!(version));
    index.insert("A".into(), json!(arch));
    index.insert("S".into(), json!(body.len()));
    for (tag, key) in [
        ("I", "size"),
        ("T", "pkgdesc"),
        ("U", "url"),
        ("L", "license"),
        ("o", "origin"),
        ("m", "maintainer"),
        ("t", "builddate"),
        ("c", "commit"),
    ] {
        if let Some(value) = get(&info, key) {
            index.insert(tag.into(), json!(value));
        }
    }
    for (tag, key) in [("D", "depend"), ("p", "provides"), ("i", "install_if")] {
        let values = all(&info, key);
        if !values.is_empty() {
            index.insert(tag.into(), json!(values.join(" ")));
        }
    }
    let metadata = json!({"description": get(&info, "pkgdesc")});
    let added = reg
        .put(
            &resolved,
            Put {
                package: name,
                version,
                metadata: &metadata,
                filename: &filename,
                key: &key,
                content_type: "application/vnd.alpine.package",
                lead: true,
                existing: Existing::Conflict,
            },
            body,
        )
        .await?;
    reg.set_file_property(added.id, INDEX, &Value::Object(index).to_string())
        .await
}

/// `{branch}/{repository}/{arch}/APKINDEX.tar.gz`.
///
/// Errors: `NotFound` for a repository without packages.
pub async fn index(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    branch: &str,
    repository: &str,
    arch: &str,
) -> Result<Vec<u8>, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Alpine, owner);
    let resolved = reg.reader().await?;
    let prefix = format!("{branch}/{repository}/");
    let mut text = String::new();
    let mut any = false;
    let mut vers: Vec<Ver> = reg.versions(&resolved, None).await?;
    vers.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then_with(|| super::util::compare_versions(&a.version, &b.version))
    });
    for ver in &vers {
        for file in &ver.files {
            if !file.composite_key.starts_with(&prefix) {
                continue;
            }
            any = true;
            let file_arch = &file.composite_key[prefix.len()..];
            if file_arch != arch && file_arch != "noarch" {
                continue;
            }
            let Some(fields) = reg
                .file_property(file.id, INDEX)
                .await?
                .and_then(|v| serde_json::from_str::<serde_json::Map<String, Value>>(&v).ok())
            else {
                continue;
            };
            for tag in [
                "C", "P", "V", "A", "S", "I", "T", "U", "L", "o", "m", "t", "c", "D", "p", "i",
            ] {
                match fields.get(tag) {
                    Some(Value::String(v)) => text.push_str(&format!("{tag}:{v}\n")),
                    Some(Value::Number(v)) => text.push_str(&format!("{tag}:{v}\n")),
                    _ => {}
                }
            }
            text.push('\n');
        }
    }
    if !any {
        return Err(Error::NotFound);
    }
    let mut tar = tar::Builder::new(Vec::new());
    let content = text.into_bytes();
    {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(0);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_uid(0);
        header.set_gid(0);
        let _ = header.set_username("root");
        let _ = header.set_groupname("root");
        header.set_cksum();
        tar.append_data(&mut header, "APKINDEX", &content[..])
            .map_err(|_| Error::Internal)?;
    }
    let raw = tar.into_inner().map_err(|_| Error::Internal)?;
    Ok(gzip(&raw))
}

/// Opens `{branch}/{repository}/{arch}/{file}`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    branch: &str,
    repository: &str,
    arch: &str,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Alpine, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, None).await?;
    let lower = filename.to_lowercase();
    for key_arch in [arch, "noarch"] {
        let key = format!("{branch}/{repository}/{key_arch}");
        if let Some(ver) = vers.iter().find(|v| v.file(&lower, &key).is_some()) {
            return reg
                .download(&resolved, &ver.package, &ver.version, filename, &key)
                .await;
        }
    }
    Err(Error::NotFound)
}

/// Deletes `{branch}/{repository}/{arch}/{file}`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    branch: &str,
    repository: &str,
    arch: &str,
    filename: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Alpine, owner);
    let resolved = reg.writer().await?;
    let vers = reg.versions(&resolved, None).await?;
    let lower = filename.to_lowercase();
    let key = format!("{branch}/{repository}/{arch}");
    let ver = vers
        .iter()
        .find(|v| v.file(&lower, &key).is_some())
        .ok_or(Error::NotFound)?;
    reg.delete_file(&resolved, &ver.package, &ver.version, filename, &key)
        .await
}
