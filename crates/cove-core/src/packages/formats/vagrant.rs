//! Vagrant (E23.13): box repository under `/api/packages/{owner}/vagrant` with Gitea's routes: `PUT
//! {name}/{version}/{provider}` uploads a `.box`, `GET|HEAD {name}` is the box metadata document that
//! `vagrant box add` reads (versions, providers, SHA-512 checksums) and `GET {name}/{version}/{provider}.box`
//! the download.
//!
//! A package is the box name, a version the box version and the file `{provider}.box`. The metadata of a
//! version holds the description of the box when its `info.json` has one.

use serde_json::{Value, json};

use super::util::{MAX_MEMBER, compare_versions, tar_gz_members};
use super::{Put, Registry, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::Existing;
use crate::packages::{FileDownload, PackageType};

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn version_ok(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 100
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

fn provider_ok(provider: &str) -> bool {
    !provider.is_empty()
        && provider.len() <= 50
        && provider
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Stores a box: the body of `PUT {name}/{version}/{provider}`.
///
/// Errors: `Invalid` (`name`, `version`, `provider`, `body`), `Conflict` for a provider that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
    provider: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Vagrant, owner);
    let resolved = reg.writer().await?;
    if !name_ok(name) {
        return Err(invalid("name"));
    }
    if !version_ok(version) {
        return Err(invalid("version"));
    }
    if !provider_ok(provider) {
        return Err(invalid("provider"));
    }
    if body.is_empty() {
        return Err(invalid("body"));
    }
    // `info.json` of a gzip-compressed box describes it; other boxes are stored as they are.
    let info = if body.starts_with(&[0x1f, 0x8b]) {
        tar_gz_members(body, |p| p.trim_start_matches("./") == "info.json", MAX_MEMBER)
            .and_then(|m| m.into_iter().next())
            .and_then(|(_, data)| serde_json::from_slice::<Value>(&data).ok())
    } else {
        None
    };
    let metadata = json!({
        "description": info.as_ref().and_then(|i| i.get("description")).and_then(Value::as_str),
        "homepage": info.as_ref().and_then(|i| i.get("homepage")).and_then(Value::as_str),
    });
    reg.put(
        &resolved,
        Put {
            package: name,
            version,
            metadata: &metadata,
            filename: &format!("{provider}.box"),
            key: "",
            content_type: "application/octet-stream",
            lead: true,
            existing: Existing::Conflict,
        },
        body,
    )
    .await?;
    Ok(())
}

/// `GET|HEAD {name}`: the box metadata document.
///
/// Errors: `NotFound`.
pub async fn metadata(ctx: &Ctx, actor: &Actor, owner: &str, name: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Vagrant, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, Some(name)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by(|a, b| compare_versions(&b.version, &a.version));
    let base = registry_url(ctx, &resolved.row.name, "vagrant");
    let description = vers
        .iter()
        .find_map(|v| v.metadata.get("description").and_then(Value::as_str))
        .unwrap_or("");
    let versions: Vec<Value> = vers
        .iter()
        .map(|ver| {
            let providers: Vec<Value> = ver
                .files
                .iter()
                .map(|file| {
                    let provider = file.name.strip_suffix(".box").unwrap_or(&file.name);
                    json!({
                        "name": provider,
                        "url": format!("{base}/{}/{}/{}", ver.package, ver.version, file.name),
                        "checksum_type": "sha512",
                        "checksum": file.sha512,
                    })
                })
                .collect();
            json!({"version": ver.version, "providers": providers})
        })
        .collect();
    Ok(json!({
        "name": vers[0].package,
        "description": description,
        "versions": versions,
    }))
}

/// Opens `{name}/{version}/{provider}.box`.
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Vagrant, owner);
    let resolved = reg.reader().await?;
    reg.download(&resolved, name, version, filename, "").await
}

/// Deletes the box of one provider (`DELETE {name}/{version}/{provider}`).
///
/// Errors: `NotFound`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
    provider: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Vagrant, owner);
    let resolved = reg.writer().await?;
    reg.delete_file(&resolved, name, version, &format!("{provider}.box"), "")
        .await
}
