//! Swift (E23.13): the Swift Package Registry of SE-0292 under `/api/packages/{owner}/swift`, as Gitea
//! serves it: `GET {scope}/{name}` lists releases, `GET {scope}/{name}/{version}` is the release metadata,
//! `GET {scope}/{name}/{version}.zip` the source archive, `GET {scope}/{name}/{version}/Package.swift` the
//! manifest (`?swift-version=` picks a `Package@swift-X.swift`), `PUT {scope}/{name}/{version}` publishes,
//! `GET identifiers?url=` finds packages by repository URL and `POST login` checks credentials.
//!
//! The package is stored as `{scope}.{name}` (the package identity of SwiftPM), the file as
//! `{scope}.{name}-{version}.zip`. The manifests are read from the archive at publish time and kept in the
//! metadata of the version together with the publish metadata (author, license and readme URLs, repository
//! URLs), so a manifest request never opens the archive.

use serde_json::{Value, json};

use super::util::{MAX_MEMBER, Zip, compare_versions, multipart};
use super::{Put, Registry, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

/// The most manifests (`Package.swift` and `Package@swift-X.swift`) kept per release.
const MAX_MANIFESTS: usize = 32;

fn scope_ok(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 39
        && scope.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !scope.ends_with('-')
        && !scope.contains("--")
        && scope.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !name.ends_with(['-', '_'])
        && !name.contains("--")
        && !name.contains("__")
        && !name.contains("-_")
        && !name.contains("_-")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn version_ok(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// The package name of a scope and name.
pub fn package_name(scope: &str, name: &str) -> String {
    format!("{scope}.{name}")
}

/// The file name of a source archive.
pub fn archive_filename(scope: &str, name: &str, version: &str) -> String {
    format!("{scope}.{name}-{version}.zip")
}

fn tools_version(text: &str) -> Option<String> {
    let line = text.lines().next()?;
    let rest = line
        .trim()
        .strip_prefix("//")?
        .trim()
        .strip_prefix("swift-tools-version")?;
    let rest = rest.trim_start_matches([':', ' ']);
    let version: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (!version.is_empty()).then_some(version)
}

/// `(file name, text)` of the manifests in a source archive: at the root or in its one top directory.
fn read_manifests(archive: &[u8]) -> Option<Vec<(String, String)>> {
    let zip = Zip::open(archive)?;
    let mut out = Vec::new();
    for entry in &zip.entries {
        let parts: Vec<&str> = entry.name.split('/').collect();
        if parts.len() > 2 {
            continue;
        }
        let file = parts.last().copied().unwrap_or("");
        let is_manifest = file == "Package.swift"
            || file
                .strip_prefix("Package@swift-")
                .and_then(|v| v.strip_suffix(".swift"))
                .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit() || b == b'.'));
        if !is_manifest || out.len() >= MAX_MANIFESTS {
            continue;
        }
        let text = String::from_utf8(zip.read(entry, MAX_MEMBER)?).ok()?;
        // The shallowest Package.swift wins when an archive has more.
        if out.iter().any(|(f, _): &(String, String)| f == file) {
            continue;
        }
        out.push((file.to_owned(), text));
    }
    out.iter().any(|(f, _)| f == "Package.swift").then_some(out)
}

/// Publishes a release: the body of `PUT {scope}/{name}/{version}`, a `multipart/form-data` body with the
/// parts `source-archive` and `metadata` (or the bare ZIP).
///
/// Returns the package name. Errors: `Invalid` (`scope`, `name`, `version`, `source-archive`, `metadata`),
/// `Conflict` for a version that exists.
#[allow(clippy::too_many_arguments)]
pub async fn publish(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    scope: &str,
    name: &str,
    version: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Swift, owner);
    let resolved = reg.writer().await?;
    if !scope_ok(scope) {
        return Err(invalid("scope"));
    }
    if !name_ok(name) {
        return Err(invalid("name"));
    }
    if !version_ok(version) {
        return Err(invalid("version"));
    }
    let (archive, publish_meta): (Vec<u8>, Value) = if content_type.starts_with("multipart/") {
        let parts = multipart(content_type, body).ok_or_else(|| invalid("body"))?;
        let archive = parts
            .iter()
            .find(|p| p.name == "source-archive" && !p.data.is_empty())
            .ok_or_else(|| invalid("source-archive"))?
            .data
            .clone();
        let meta = match parts.iter().find(|p| p.name == "metadata") {
            Some(p) => serde_json::from_slice(&p.data).map_err(|_| invalid("metadata"))?,
            None => Value::Null,
        };
        (archive, meta)
    } else {
        (body.to_vec(), Value::Null)
    };
    let manifests = read_manifests(&archive).ok_or_else(|| invalid("source-archive"))?;
    let package = package_name(scope, name);
    if reg.version(&resolved, &package, version).await.is_ok() {
        return Err(exists());
    }
    let urls: Vec<String> = publish_meta
        .get("repositoryURLs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let metadata = json!({
        "scope": scope,
        "name": name,
        "description": publish_meta.get("description").and_then(Value::as_str),
        "author": publish_meta.get("author").cloned().unwrap_or(Value::Null),
        "licenseURL": publish_meta.get("licenseURL").and_then(Value::as_str),
        "readmeURL": publish_meta.get("readmeURL").and_then(Value::as_str),
        "repositoryURLs": urls,
        "manifests": manifests.iter().map(|(f, t)| json!({"file": f, "text": t})).collect::<Vec<_>>(),
    });
    let staged = StagedBlob::from_bytes(ctx, &archive).await?;
    reg.put_staged(
        &resolved,
        Put {
            package: &package,
            version,
            metadata: &metadata,
            filename: &archive_filename(scope, name, version),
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

/// The URL of a release: `{registry}/{scope}/{name}/{version}`.
pub fn release_url(ctx: &Ctx, owner: &str, scope: &str, name: &str, version: &str) -> String {
    format!("{}/{scope}/{name}/{version}", registry_url(ctx, owner, "swift"))
}

/// `GET {scope}/{name}`: the releases, `version -> {url}`.
///
/// Errors: `NotFound`.
pub async fn releases(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    scope: &str,
    name: &str,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Swift, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, Some(&package_name(scope, name))).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by(|a, b| compare_versions(&b.version, &a.version));
    let mut map = serde_json::Map::new();
    for ver in &vers {
        map.insert(
            ver.version.clone(),
            json!({"url": release_url(ctx, &resolved.row.name, scope, name, &ver.version)}),
        );
    }
    Ok(json!({"releases": map}))
}

/// `GET {scope}/{name}/{version}`: the metadata of a release.
///
/// Errors: `NotFound`.
pub async fn release(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    scope: &str,
    name: &str,
    version: &str,
) -> Result<Value, Error> {
    let _ = ctx;
    let reg = Registry::new(ctx, actor, PackageType::Swift, owner);
    let resolved = reg.reader().await?;
    let ver = reg
        .version(&resolved, &package_name(scope, name), version)
        .await?;
    let checksum = ver.lead().map(|f| f.sha256.clone()).unwrap_or_default();
    let meta = &ver.metadata;
    let mut info = serde_json::Map::new();
    for key in ["description", "licenseURL", "readmeURL"] {
        if let Some(v) = meta.get(key).filter(|v| !v.is_null()) {
            info.insert(key.into(), v.clone());
        }
    }
    if let Some(author) = meta.get("author").filter(|v| !v.is_null()) {
        info.insert("author".into(), author.clone());
    }
    if let Some(urls) = meta
        .get("repositoryURLs")
        .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
    {
        info.insert("repositoryURLs".into(), urls.clone());
    }
    info.insert(
        "originalPublicationTime".into(),
        json!(super::util::rfc3339(ver.created_at)),
    );
    Ok(json!({
        "id": package_name(scope, name),
        "version": ver.version,
        "resources": [{"name": "source-archive", "type": "application/zip", "checksum": checksum}],
        "metadata": info,
    }))
}

/// A manifest of a release.
#[derive(Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The Swift file.
    pub text: String,
    /// The other manifests as `(file name, swift-version, swift-tools-version)`.
    pub alternates: Vec<(String, String, Option<String>)>,
}

/// `GET {scope}/{name}/{version}/Package.swift`.
///
/// Errors: `NotFound`.
pub async fn manifest(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    scope: &str,
    name: &str,
    version: &str,
    swift_version: Option<&str>,
) -> Result<Manifest, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Swift, owner);
    let resolved = reg.reader().await?;
    let ver = reg
        .version(&resolved, &package_name(scope, name), version)
        .await?;
    let list = ver
        .metadata
        .get("manifests")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let get = |file: &str| {
        list.iter()
            .find(|m| m.get("file").and_then(Value::as_str) == Some(file))
            .and_then(|m| m.get("text").and_then(Value::as_str))
    };
    let wanted = swift_version.map(|v| format!("Package@swift-{v}.swift"));
    let text = wanted
        .as_deref()
        .and_then(get)
        .or_else(|| get("Package.swift"))
        .ok_or(Error::NotFound)?
        .to_owned();
    let alternates = list
        .iter()
        .filter_map(|m| {
            let file = m.get("file")?.as_str()?;
            let v = file.strip_prefix("Package@swift-")?.strip_suffix(".swift")?;
            Some((
                file.to_owned(),
                v.to_owned(),
                tools_version(m.get("text")?.as_str()?),
            ))
        })
        .collect();
    Ok(Manifest { text, alternates })
}

/// Opens `{scope}/{name}/{version}.zip`.
///
/// Errors: `NotFound`.
pub async fn archive(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    scope: &str,
    name: &str,
    version: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Swift, owner);
    let resolved = reg.reader().await?;
    reg.download(
        &resolved,
        &package_name(scope, name),
        version,
        &archive_filename(scope, name, version),
        "",
    )
    .await
}

fn normalize_url(url: &str) -> String {
    let url = url.trim().to_lowercase();
    let url = url.strip_suffix('/').unwrap_or(&url);
    let url = url.strip_suffix(".git").unwrap_or(url);
    url.replace("git@", "")
        .replace("ssh://", "")
        .replace("https://", "")
        .replace("http://", "")
        .replace(':', "/")
}

/// `GET identifiers?url=`: the packages published with that repository URL.
///
/// Errors: `NotFound` when there is none.
pub async fn identifiers(ctx: &Ctx, actor: &Actor, owner: &str, url: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Swift, owner);
    let resolved = reg.reader().await?;
    let wanted = normalize_url(url);
    let mut found: Vec<String> = Vec::new();
    for ver in reg.versions(&resolved, None).await? {
        let hit = ver
            .metadata
            .get("repositoryURLs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|u| normalize_url(u) == wanted);
        if hit && !found.contains(&ver.package) {
            found.push(ver.package.clone());
        }
    }
    if found.is_empty() {
        return Err(Error::NotFound);
    }
    found.sort();
    Ok(json!({"identifiers": found}))
}

/// `POST login`: succeeds for a caller who may publish below the owner.
pub async fn login(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<(), Error> {
    Registry::new(ctx, actor, PackageType::Swift, owner)
        .writer()
        .await
        .map(|_| ())
}

/// Deletes a release (`DELETE {scope}/{name}/{version}`).
///
/// Errors: `NotFound`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    scope: &str,
    name: &str,
    version: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Swift, owner);
    let resolved = reg.writer().await?;
    reg.delete_version(&resolved, &package_name(scope, name), version)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_and_names_follow_the_registry_rules() {
        assert!(scope_ok("mona") && scope_ok("a-b"));
        assert!(!scope_ok("a--b") && !scope_ok("-a") && !scope_ok("a_b"));
        assert!(name_ok("LinkedList") && name_ok("a_b-c"));
        assert!(!name_ok("a__b") && !name_ok("a-") && !name_ok("a.b"));
    }

    #[test]
    fn tools_versions_are_read_from_the_first_line() {
        assert_eq!(
            tools_version("// swift-tools-version:5.5\nimport X"),
            Some("5.5".into())
        );
        assert_eq!(
            tools_version("// swift-tools-version: 5.9.1\n"),
            Some("5.9.1".into())
        );
        assert_eq!(tools_version("import X"), None);
    }

    #[test]
    fn repository_urls_are_compared_loosely() {
        assert_eq!(
            normalize_url("https://github.com/mona/LinkedList.git"),
            normalize_url("git@github.com:mona/linkedlist")
        );
    }
}
