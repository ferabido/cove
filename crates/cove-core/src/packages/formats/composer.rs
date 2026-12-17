//! Composer (E23.11): a Composer repository under `/api/packages/{owner}/composer` (`packages.json` with the
//! v2 `metadata-url`, `list`, `search`, ZIP uploads with `PUT ?version=`, downloads and deletes).
//!
//! A package is `vendor/name` (lowercase). The upload is a ZIP that holds a `composer.json` (at the root or
//! one directory down); the metadata of a version is that document, which the repository serves with a
//! `dist` entry added.

use serde_json::{Map, Value, json};

use super::util::{MAX_MEMBER, Zip, compare_versions, rfc3339};
use super::{Put, Registry, Ver, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

/// Whether a name is `vendor/name` with lowercase letters, digits and `_ . -`.
pub fn valid_name(name: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-'))
    };
    name.len() <= 214
        && name
            .split_once('/')
            .is_some_and(|(v, n)| part(v) && part(n) && !n.contains('/'))
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_'))
}

/// `1.2` to `1.2.0.0`; `None` for a version that is not plain numeric.
fn normalized(version: &str) -> Option<String> {
    let version = version.strip_prefix('v').unwrap_or(version);
    let parts: Vec<&str> = version.split('.').collect();
    if parts.len() > 4
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let mut parts: Vec<String> = parts.iter().map(|p| (*p).to_owned()).collect();
    while parts.len() < 4 {
        parts.push("0".into());
    }
    Some(parts.join("."))
}

/// `packages.json`.
pub async fn root(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Composer, owner);
    let resolved = reg.reader().await?;
    let base = registry_url(ctx, &resolved.row.name, "composer");
    Ok(json!({
        "packages": [],
        "metadata-url": format!("{base}/p2/%package%.json"),
        "search": format!("{base}/search.json?q=%query%&type=%type%"),
        "list": format!("{base}/list.json"),
    }))
}

/// Uploads a package ZIP (`PUT ?version=`).
///
/// Errors: `Invalid` (`body`, `composer.json`, `name`, `version`), `Conflict` for a version that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    version: Option<&str>,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Composer, owner);
    let resolved = reg.writer().await?;
    let zip = Zip::open(body).ok_or_else(|| invalid("body"))?;
    let entry = zip
        .entries
        .iter()
        .filter(|e| {
            e.name == "composer.json"
                || (e.name.ends_with("/composer.json") && e.name.matches('/').count() == 1)
        })
        .min_by_key(|e| e.name.len())
        .ok_or_else(|| invalid("composer.json"))?;
    let raw = zip
        .read(entry, MAX_MEMBER)
        .ok_or_else(|| invalid("composer.json"))?;
    let mut doc: Map<String, Value> = serde_json::from_slice(&raw).map_err(|_| invalid("composer.json"))?;
    let name = doc
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| valid_name(n))
        .ok_or_else(|| invalid("name"))?
        .to_owned();
    let version = version
        .map(str::to_owned)
        .or_else(|| doc.get("version").and_then(Value::as_str).map(str::to_owned))
        .filter(|v| valid_version(v))
        .ok_or_else(|| invalid("version"))?;
    if reg.version(&resolved, &name, &version).await.is_ok() {
        return Err(exists());
    }
    doc.remove("version");
    doc.remove("dist");
    doc.remove("source");
    let staged = StagedBlob::from_bytes(ctx, body).await?;
    let filename = format!("{}.{version}.zip", name.replace('/', "-"));
    reg.put_staged(
        &resolved,
        Put {
            package: &name,
            version: &version,
            metadata: &Value::Object(doc),
            filename: &filename,
            key: "",
            content_type: "application/zip",
            lead: true,
            existing: Existing::Conflict,
        },
        &staged,
    )
    .await?;
    Ok(())
}

fn entry(base: &str, ver: &Ver) -> Value {
    let mut out = ver.metadata.as_object().cloned().unwrap_or_default();
    out.insert("name".into(), json!(ver.package));
    out.insert("version".into(), json!(ver.version));
    if let Some(n) = normalized(&ver.version) {
        out.insert("version_normalized".into(), json!(n));
    }
    out.insert("time".into(), json!(rfc3339(ver.created_at)));
    if let Some(file) = ver.lead() {
        out.insert(
            "dist".into(),
            json!({
                "type": "zip",
                "url": format!("{base}/files/{}/{}/{}", ver.package, super::util::encode_path(&ver.version), file.name),
                "reference": file.sha1,
                "shasum": file.sha1,
            }),
        );
    }
    Value::Object(out)
}

/// The metadata of a package for `p2/{vendor}/{name}.json`.
pub async fn metadata(ctx: &Ctx, actor: &Actor, owner: &str, name: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Composer, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, Some(name)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by(|a, b| compare_versions(&b.version, &a.version));
    let base = registry_url(ctx, &resolved.row.name, "composer");
    let key = vers[0].package.clone();
    Ok(json!({"packages": {key: vers.iter().map(|v| entry(&base, v)).collect::<Vec<_>>()}}))
}

/// `list.json`: the names of the packages.
pub async fn list(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Composer, owner);
    let resolved = reg.reader().await?;
    let mut names: Vec<String> = reg
        .versions(&resolved, None)
        .await?
        .into_iter()
        .map(|v| v.package)
        .collect();
    names.sort();
    names.dedup();
    Ok(json!({"packageNames": names}))
}

/// `search.json?q=`.
pub async fn search(ctx: &Ctx, actor: &Actor, owner: &str, query: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Composer, owner);
    let resolved = reg.reader().await?;
    let needle = query.to_lowercase();
    let mut results: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for v in reg.versions(&resolved, None).await? {
        if seen.contains(&v.package) || !(needle.is_empty() || v.package.contains(&needle)) {
            continue;
        }
        seen.push(v.package.clone());
        results.push(json!({
            "name": v.package,
            "description": v.metadata.get("description").cloned().unwrap_or(json!("")),
        }));
    }
    results.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({"total": results.len(), "results": results}))
}

/// Opens a package ZIP.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Composer, owner);
    let resolved = reg.reader().await?;
    reg.download(&resolved, name, version, filename, "").await
}

/// Deletes a version, or with `version` `None` the package.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: Option<&str>,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Composer, owner);
    let resolved = reg.writer().await?;
    match version {
        Some(v) => reg.delete_version(&resolved, name, v).await,
        None => {
            reg.package_row(&resolved, name).await?;
            reg.delete_package(&resolved, name).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_versions() {
        assert!(valid_name("acme/tool"));
        assert!(!valid_name("Acme/tool"));
        assert!(!valid_name("tool"));
        assert_eq!(normalized("1.2").as_deref(), Some("1.2.0.0"));
        assert_eq!(normalized("v2.0.1").as_deref(), Some("2.0.1.0"));
        assert_eq!(normalized("1.0-beta"), None);
    }
}
