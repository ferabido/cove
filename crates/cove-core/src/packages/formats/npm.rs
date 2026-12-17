//! npm (E23.5): the registry API of Gitea's npm packages (`/api/packages/{owner}/npm/...`): publish with
//! `npm publish`, packuments, tarballs, dist-tags, search and unpublish.
//!
//! A package's name is `name` or `@scope/name`. Each version is one tarball file `{name}-{version}.tgz`;
//! the metadata of the version is its `package.json` plus `dist` digests and the readme. Dist-tags are
//! properties of the package (`tag.{tag}` = version).

use serde_json::{Map, Value, json};

use super::util::{base64, rfc3339_millis, unbase64, unhex};
use super::{Put, Registry, Ver, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::PackageType;
use crate::packages::blobs::{Existing, StagedBlob};

const TAG: &str = "tag.";

/// Whether a package name is valid: `name` or `@scope/name`, lowercase letters, digits and `-._~`.
pub fn valid_name(name: &str) -> bool {
    fn part(text: &str) -> bool {
        !text.is_empty()
            && !text.starts_with(['.', '_'])
            && text.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.' | b'_' | b'~')
            })
    }
    if name.len() > 214 {
        return false;
    }
    match name.strip_prefix('@') {
        Some(rest) => rest
            .split_once('/')
            .is_some_and(|(scope, n)| part(scope) && part(n)),
        None => part(name),
    }
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// The file name of a version's tarball.
pub fn tarball_name(package: &str, version: &str) -> String {
    let base = package.rsplit('/').next().unwrap_or(package);
    format!("{base}-{version}.tgz")
}

/// Publishes the version in the body of `PUT /{name}` (the document `npm publish` sends).
///
/// Errors: `Invalid` for a body that is no publish document or names that do not match, `Conflict` for a
/// version that exists, as `Registry::writer`.
pub async fn publish(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    url_name: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let owner = reg.writer().await?;
    let doc: Value = serde_json::from_slice(body).map_err(|_| invalid("body"))?;
    let name = doc
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("name"))?;
    if !valid_name(name) || !name.eq_ignore_ascii_case(url_name) {
        return Err(invalid("name"));
    }
    let versions = doc
        .get("versions")
        .and_then(Value::as_object)
        .filter(|v| v.len() == 1)
        .ok_or_else(|| invalid("versions"))?;
    let (version, manifest) = versions.iter().next().ok_or_else(|| invalid("versions"))?;
    if !valid_version(version) {
        return Err(invalid("version"));
    }
    let attachments = doc
        .get("_attachments")
        .and_then(Value::as_object)
        .filter(|a| a.len() == 1)
        .ok_or_else(|| invalid("_attachments"))?;
    let attachment = attachments
        .values()
        .next()
        .ok_or_else(|| invalid("_attachments"))?;
    let data = attachment
        .get("data")
        .and_then(Value::as_str)
        .and_then(unbase64)
        .filter(|d| !d.is_empty())
        .ok_or_else(|| invalid("data"))?;
    if reg.version(&owner, name, version).await.is_ok() {
        return Err(exists());
    }
    let staged = StagedBlob::from_bytes(ctx, &data).await?;

    let mut meta: Map<String, Value> = manifest.as_object().cloned().unwrap_or_default();
    for key in ["_id", "_nodeVersion", "_npmVersion", "dist", "_from", "_resolved"] {
        meta.remove(key);
    }
    meta.insert("name".into(), json!(name));
    meta.insert("version".into(), json!(version));
    if let Some(readme) = doc.get("readme").or_else(|| manifest.get("readme")) {
        meta.insert("readme".into(), readme.clone());
    }
    let integrity = unhex(&staged.sha512)
        .map(|d| format!("sha512-{}", base64(&d)))
        .unwrap_or_default();
    meta.insert(
        "dist".into(),
        json!({"shasum": staged.sha1, "integrity": integrity}),
    );
    let filename = tarball_name(name, version);
    reg.put_staged(
        &owner,
        Put {
            package: name,
            version,
            metadata: &Value::Object(meta),
            filename: &filename,
            key: "",
            content_type: "application/octet-stream",
            lead: true,
            existing: Existing::Conflict,
        },
        &staged,
    )
    .await?;

    let package = reg.package_row(&owner, name).await?;
    let mut tags: Vec<(String, String)> = doc
        .get("dist-tags")
        .and_then(Value::as_object)
        .map(|t| {
            t.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    if tags.is_empty() {
        tags.push(("latest".into(), version.clone()));
    }
    for (tag, target) in tags {
        if valid_tag(&tag) && target == *version {
            reg.set_package_property(&package, &format!("{TAG}{tag}"), Some(&target))
                .await?;
        }
    }
    Ok(())
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

async fn tags_of(
    reg: &Registry<'_>,
    owner: &crate::packages::Resolved,
    name: &str,
    vers: &[Ver],
) -> Result<Map<String, Value>, Error> {
    let package = reg.package_row(owner, name).await?;
    let mut tags = Map::new();
    for (key, value) in reg.package_properties(&package).await? {
        if let Some(tag) = key.strip_prefix(TAG)
            && vers.iter().any(|v| v.version == value)
        {
            tags.insert(tag.to_owned(), json!(value));
        }
    }
    if !tags.contains_key("latest")
        && let Some(newest) = vers
            .iter()
            .filter(|v| !super::util::is_prerelease(&v.version))
            .max_by(|a, b| super::util::compare_versions(&a.version, &b.version))
            .or_else(|| {
                vers.iter()
                    .max_by(|a, b| super::util::compare_versions(&a.version, &b.version))
            })
    {
        tags.insert("latest".into(), json!(newest.version));
    }
    Ok(tags)
}

/// The packument of a package: `GET /{name}`.
///
/// Errors: `NotFound`.
pub async fn packument(ctx: &Ctx, actor: &Actor, owner: &str, name: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, Some(name)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by_key(|v| (v.created_at, v.version.clone()));
    let tags = tags_of(&reg, &resolved, name, &vers).await?;
    let base = registry_url(ctx, &resolved.row.name, "npm");
    let package_name = vers[0].package.clone();
    let mut versions = Map::new();
    let mut time = Map::new();
    time.insert("created".into(), json!(rfc3339_millis(vers[0].created_at)));
    time.insert(
        "modified".into(),
        json!(rfc3339_millis(vers[vers.len() - 1].created_at)),
    );
    for v in &vers {
        let mut meta = v.metadata.as_object().cloned().unwrap_or_default();
        let filename = tarball_name(&package_name, &v.version);
        let mut dist = meta
            .remove("dist")
            .and_then(|d| d.as_object().cloned())
            .unwrap_or_default();
        dist.insert(
            "tarball".into(),
            json!(format!("{base}/{package_name}/-/{}/{filename}", v.version)),
        );
        meta.insert("dist".into(), Value::Object(dist));
        meta.insert("_id".into(), json!(format!("{package_name}@{}", v.version)));
        meta.remove("readme");
        versions.insert(v.version.clone(), Value::Object(meta));
        time.insert(v.version.clone(), json!(rfc3339_millis(v.created_at)));
    }
    let newest = &vers[vers.len() - 1].metadata;
    let mut out = Map::new();
    out.insert("_id".into(), json!(package_name));
    out.insert("name".into(), json!(package_name));
    for key in [
        "description",
        "homepage",
        "keywords",
        "repository",
        "author",
        "license",
        "readme",
    ] {
        if let Some(value) = newest.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    out.insert("dist-tags".into(), Value::Object(tags));
    out.insert("versions".into(), Value::Object(versions));
    out.insert("time".into(), Value::Object(time));
    Ok(Value::Object(out))
}

/// Opens a tarball: `GET /{name}/-/{version}/{filename}` (a missing `version` is read from the file name).
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: Option<&str>,
    filename: &str,
) -> Result<crate::packages::FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let resolved = reg.reader().await?;
    let version = match version {
        Some(v) => v.to_owned(),
        None => {
            let base = name.rsplit('/').next().unwrap_or(name);
            filename
                .strip_prefix(&format!("{base}-"))
                .and_then(|r| r.strip_suffix(".tgz"))
                .ok_or(Error::NotFound)?
                .to_owned()
        }
    };
    reg.download(&resolved, name, &version, filename, "").await
}

/// Unpublishes one version, or with `version` `None` the whole package.
///
/// Errors: `NotFound`, `Forbidden`.
pub async fn unpublish(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: Option<&str>,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let resolved = reg.writer().await?;
    match version {
        Some(version) => reg.delete_version(&resolved, name, version).await,
        None => {
            reg.package_row(&resolved, name).await?;
            reg.delete_package(&resolved, name).await
        }
    }
}

/// The dist-tags of a package.
pub async fn list_tags(ctx: &Ctx, actor: &Actor, owner: &str, name: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, Some(name)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(Value::Object(tags_of(&reg, &resolved, name, &vers).await?))
}

/// Points a dist-tag at a version.
///
/// Errors: `NotFound` (package or version), `Invalid` on `tag`.
pub async fn set_tag(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    tag: &str,
    version: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let resolved = reg.writer().await?;
    if !valid_tag(tag) {
        return Err(invalid("tag"));
    }
    reg.version(&resolved, name, version).await?;
    let package = reg.package_row(&resolved, name).await?;
    reg.set_package_property(&package, &format!("{TAG}{tag}"), Some(version))
        .await
}

/// Removes a dist-tag.
pub async fn delete_tag(ctx: &Ctx, actor: &Actor, owner: &str, name: &str, tag: &str) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let resolved = reg.writer().await?;
    let package = reg.package_row(&resolved, name).await?;
    reg.set_package_property(&package, &format!("{TAG}{tag}"), None)
        .await
}

/// The search of `GET /-/v1/search`.
pub async fn search(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    text: &str,
    size: usize,
    from: usize,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Npm, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, None).await?;
    let needle = text.to_lowercase();
    let mut latest: Vec<&Ver> = Vec::new();
    for v in &vers {
        match latest.iter_mut().find(|l| l.package == v.package) {
            Some(slot) => {
                if super::util::compare_versions(&v.version, &slot.version).is_gt() {
                    *slot = v;
                }
            }
            None => latest.push(v),
        }
    }
    latest.sort_by(|a, b| a.package.cmp(&b.package));
    let hits: Vec<&&Ver> = latest
        .iter()
        .filter(|v| {
            needle.is_empty()
                || v.package.to_lowercase().contains(&needle)
                || v.metadata
                    .get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|d| d.to_lowercase().contains(&needle))
        })
        .collect();
    let objects: Vec<Value> = hits
        .iter()
        .skip(from)
        .take(size.clamp(1, 250))
        .map(|v| {
            json!({"package": {
                "name": v.package,
                "scope": v.package.strip_prefix('@').and_then(|s| s.split('/').next()).unwrap_or("unscoped"),
                "version": v.version,
                "description": v.metadata.get("description").cloned().unwrap_or(Value::Null),
                "date": rfc3339_millis(v.created_at),
                "keywords": v.metadata.get("keywords").cloned().unwrap_or(json!([])),
                "publisher": {"username": owner},
                "maintainers": [{"username": owner}],
                "links": {},
            }, "score": {"final": 1.0, "detail": {"quality": 1.0, "popularity": 1.0, "maintenance": 1.0}}, "searchScore": 1.0})
        })
        .collect();
    Ok(json!({"objects": objects, "total": hits.len(), "time": rfc3339_millis(ctx.now())}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_npm() {
        assert!(valid_name("left-pad"));
        assert!(valid_name("@scope/pkg.js"));
        assert!(!valid_name("@scope"));
        assert!(!valid_name("Upper"));
        assert!(!valid_name("_hidden"));
        assert_eq!(tarball_name("@s/p", "1.0.0"), "p-1.0.0.tgz");
    }
}
