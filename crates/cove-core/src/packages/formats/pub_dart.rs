//! Pub (E23.13): the hosted pub repository API (Dart and Flutter) under `/api/packages/{owner}/pub`, with
//! Gitea's routes: `GET api/packages/{name}` (all versions), `GET api/packages/{name}/{version}`, the upload
//! flow of `dart pub publish` (`GET api/packages/versions/new`, `POST api/packages/versions/newUpload`,
//! `GET api/packages/versions/newUploadFinish`) and the archives `GET api/archives/{name}-{version}.tar.gz`.
//!
//! A package is the pubspec `name`, a version the pubspec `version`; the file is `{name}-{version}.tar.gz`.
//! The metadata of a version is its `pubspec.yaml` as JSON.

use serde_json::{Map, Value, json};
use yaml_rust2::YamlLoader;

use super::util::{
    MAX_MEMBER, compare_versions, is_prerelease, multipart, rfc3339_millis, tar_gz_members, yaml_to_json,
};
use super::{Put, Registry, Ver, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn version_ok(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// The file name of a package archive.
pub fn archive_filename(name: &str, version: &str) -> String {
    format!("{name}-{version}.tar.gz")
}

/// `GET api/packages/versions/new`: where `dart pub publish` posts the archive. Needs write access.
pub async fn new_upload(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pub, owner);
    let resolved = reg.writer().await?;
    Ok(json!({
        "url": format!("{}/api/packages/versions/newUpload", registry_url(ctx, &resolved.row.name, "pub")),
        "fields": {},
    }))
}

/// The URL `newUpload` answers with after a stored upload.
pub fn finish_url(ctx: &Ctx, owner: &str) -> String {
    format!(
        "{}/api/packages/versions/newUploadFinish",
        registry_url(ctx, owner, "pub")
    )
}

/// `GET api/packages/versions/newUploadFinish`.
pub fn finish() -> Value {
    json!({"success": {"message": "Successfully uploaded package."}})
}

/// Stores a package archive: the multipart body of `POST api/packages/versions/newUpload` (field `file`).
///
/// Errors: `Invalid` (`body`, `file`, `pubspec`, `name`, `version`), `Conflict` for a version that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pub, owner);
    let resolved = reg.writer().await?;
    let parts = multipart(content_type, body).ok_or_else(|| invalid("body"))?;
    let archive = parts
        .iter()
        .find(|p| p.name == "file" && !p.data.is_empty())
        .ok_or_else(|| invalid("file"))?;
    let members = tar_gz_members(
        &archive.data,
        |p| p.trim_start_matches("./") == "pubspec.yaml",
        MAX_MEMBER,
    )
    .filter(|m| !m.is_empty())
    .ok_or_else(|| invalid("pubspec"))?;
    let text = std::str::from_utf8(&members[0].1).map_err(|_| invalid("pubspec"))?;
    let docs = YamlLoader::load_from_str(text).map_err(|_| invalid("pubspec"))?;
    let Some(Value::Object(spec)) = docs.first().map(|d| yaml_to_json(d, 0)) else {
        return Err(invalid("pubspec"));
    };
    let name = spec
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| name_ok(n))
        .ok_or_else(|| invalid("name"))?
        .to_owned();
    let version = spec
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| version_ok(v))
        .ok_or_else(|| invalid("version"))?
        .to_owned();
    if reg.version(&resolved, &name, &version).await.is_ok() {
        return Err(exists());
    }
    let staged = StagedBlob::from_bytes(ctx, &archive.data).await?;
    reg.put_staged(
        &resolved,
        Put {
            package: &name,
            version: &version,
            metadata: &Value::Object(spec),
            filename: &archive_filename(&name, &version),
            key: "",
            content_type: "application/gzip",
            lead: true,
            existing: Existing::Conflict,
        },
        &staged,
    )
    .await?;
    Ok(())
}

fn version_json(base: &str, ver: &Ver) -> Value {
    let mut entry = Map::new();
    entry.insert("version".into(), json!(ver.version));
    entry.insert(
        "archive_url".into(),
        json!(format!(
            "{base}/api/archives/{}",
            archive_filename(&ver.package, &ver.version)
        )),
    );
    if let Some(file) = ver.lead() {
        entry.insert("archive_sha256".into(), json!(file.sha256));
    }
    entry.insert("pubspec".into(), ver.metadata.clone());
    entry.insert("published".into(), json!(rfc3339_millis(ver.created_at)));
    Value::Object(entry)
}

/// `GET api/packages/{name}`: the versions of a package.
///
/// Errors: `NotFound`.
pub async fn package(ctx: &Ctx, actor: &Actor, owner: &str, name: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pub, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, Some(name)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by(|a, b| compare_versions(&a.version, &b.version));
    let base = registry_url(ctx, &resolved.row.name, "pub");
    let latest = vers
        .iter()
        .rfind(|v| !is_prerelease(&v.version))
        .or_else(|| vers.last())
        .map(|v| version_json(&base, v))
        .unwrap_or(Value::Null);
    Ok(json!({
        "name": vers[0].package,
        "latest": latest,
        "versions": vers.iter().map(|v| version_json(&base, v)).collect::<Vec<_>>(),
    }))
}

/// `GET api/packages/{name}/{version}`.
///
/// Errors: `NotFound`.
pub async fn version(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pub, owner);
    let resolved = reg.reader().await?;
    let ver = reg.version(&resolved, name, version).await?;
    Ok(version_json(&registry_url(ctx, &resolved.row.name, "pub"), &ver))
}

/// Opens `api/archives/{name}-{version}.tar.gz`.
///
/// Errors: `NotFound`.
pub async fn download(ctx: &Ctx, actor: &Actor, owner: &str, filename: &str) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pub, owner);
    let resolved = reg.reader().await?;
    // Package names have no `-`; versions may.
    let stem = filename.strip_suffix(".tar.gz").ok_or(Error::NotFound)?;
    let (name, version) = stem.split_once('-').ok_or(Error::NotFound)?;
    reg.download(&resolved, name, version, filename, "").await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_versions_follow_pub_rules() {
        assert!(name_ok("my_pkg2"));
        assert!(!name_ok("My-Pkg"));
        assert!(!name_ok("2pkg"));
        assert!(version_ok("1.0.0-beta.1+3"));
        assert!(!version_ok("v1"));
    }
}
