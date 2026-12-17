//! Chef (E23.x, #332): a Supermarket-compatible cookbook source under `/api/packages/{owner}/chef`
//! (`/api/v1/universe`, `/cookbooks`, `/search`, ...), the API that Berkshelf, Policyfile and
//! `knife supermarket` use. The URL layout and the answers follow Gitea's `routers/api/packages/chef` (MIT,
//! see THIRD-PARTY-NOTICES.md); the code is our own.
//!
//! A package is the cookbook name, a version is the cookbook version, the file is `{name}-{version}.tgz`.
//! The metadata of a version is the `metadata.json` of the cookbook (a `metadata.rb` with the plain
//! `name`, `version`, `depends` ... lines is read when the tarball has no `metadata.json`). Gitea checks the
//! signed `X-Ops-*` headers of the Chef client against a public key of the user; this server does not: it
//! takes the credentials the other registries take (Basic with a password or access token, or Bearer), so
//! `knife supermarket share` cannot publish here yet, `curl` can (see `docs/dev/packages.md`).

use serde_json::{Map, Value, json};

use super::util::{MAX_MEMBER, compare_versions, multipart, rfc3339_millis, tar_gz_members};
use super::{Put, Registry, Ver, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Chef versions: two or three numbers (`1.0`, `1.2.3`).
fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The quoted strings of a `metadata.rb` line.
fn quoted(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\'' || c == '"' {
            let text: String = chars.by_ref().take_while(|d| *d != c).collect();
            out.push(text);
        }
    }
    out
}

fn metadata_from_rb(text: &str) -> Value {
    let mut meta = Map::new();
    let mut depends = Map::new();
    let mut platforms = Map::new();
    for line in text.lines() {
        let line = line.trim();
        let Some((word, rest)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let strings = quoted(rest);
        let first = strings.first().cloned().unwrap_or_default();
        match word {
            "name" | "version" | "description" | "long_description" | "maintainer" | "maintainer_email"
            | "license" | "source_url" | "issues_url" => {
                meta.insert(word.to_owned(), json!(first));
            }
            "depends" => {
                depends.insert(
                    first,
                    json!(strings.get(1).cloned().unwrap_or_else(|| ">= 0.0.0".into())),
                );
            }
            "supports" => {
                platforms.insert(
                    first,
                    json!(strings.get(1).cloned().unwrap_or_else(|| ">= 0.0.0".into())),
                );
            }
            _ => {}
        }
    }
    meta.insert("dependencies".into(), Value::Object(depends));
    meta.insert("platforms".into(), Value::Object(platforms));
    Value::Object(meta)
}

/// Publishes a cookbook: the multipart body of `POST /api/v1/cookbooks` (`cookbook` is the JSON with the
/// category, `tarball` the archive).
///
/// Errors: `Invalid` (`body`, `tarball`, `metadata`, `name`, `version`), `Conflict` for a version that
/// exists.
pub async fn publish(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    content_type: &str,
    body: &[u8],
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Chef, owner);
    let resolved = reg.writer().await?;
    let parts = multipart(content_type, body).ok_or_else(|| invalid("body"))?;
    let tarball = parts
        .iter()
        .find(|p| p.name == "tarball" && !p.data.is_empty())
        .ok_or_else(|| invalid("tarball"))?;
    let category = parts
        .iter()
        .find(|p| p.name == "cookbook")
        .and_then(|p| serde_json::from_slice::<Value>(&p.data).ok())
        .and_then(|v| v.get("category").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    let members = tar_gz_members(
        &tarball.data,
        |p| {
            let p = p.trim_start_matches("./");
            p.split('/').count() == 2 && (p.ends_with("/metadata.json") || p.ends_with("/metadata.rb"))
        },
        MAX_MEMBER,
    )
    .filter(|m| !m.is_empty())
    .ok_or_else(|| invalid("tarball"))?;
    let json_member = members.iter().find(|(p, _)| p.ends_with("/metadata.json"));
    let mut meta = match (json_member, members.first()) {
        (Some((_, bytes)), _) => match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Object(map)) => Value::Object(map),
            _ => return Err(invalid("metadata")),
        },
        (None, Some((_, bytes))) => {
            metadata_from_rb(std::str::from_utf8(bytes).map_err(|_| invalid("metadata"))?)
        }
        _ => return Err(invalid("metadata")),
    };
    let name = meta
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| valid_name(n))
        .ok_or_else(|| invalid("name"))?
        .to_owned();
    let version = meta
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| valid_version(v))
        .ok_or_else(|| invalid("version"))?
        .to_owned();
    if reg.version(&resolved, &name, &version).await.is_ok() {
        return Err(exists());
    }
    if let Value::Object(map) = &mut meta {
        map.insert("category".into(), json!(category));
    }
    let staged = StagedBlob::from_bytes(ctx, &tarball.data).await?;
    reg.put_staged(
        &resolved,
        Put {
            package: &name,
            version: &version,
            metadata: &meta,
            filename: &format!("{name}-{version}.tgz"),
            key: "",
            content_type: "application/gzip",
            lead: true,
            existing: Existing::Conflict,
        },
        &staged,
    )
    .await?;
    Ok(json!({"uri": format!("{}/cookbooks/{name}", api_base(ctx, owner))}))
}

fn api_base(ctx: &Ctx, owner: &str) -> String {
    format!("{}/api/v1", registry_url(ctx, owner, "chef"))
}

fn text<'a>(meta: &'a Value, key: &str) -> &'a str {
    meta.get(key).and_then(Value::as_str).unwrap_or("")
}

fn object(meta: &Value, key: &str) -> Value {
    match meta.get(key) {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        _ => json!({}),
    }
}

fn sorted_newest_first(mut vers: Vec<Ver>) -> Vec<Ver> {
    vers.sort_by(|a, b| compare_versions(&b.version, &a.version));
    vers
}

/// `GET /api/v1/universe`: every cookbook with its versions and dependencies (Berkshelf and Policyfile).
pub async fn universe(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Chef, owner);
    let resolved = reg.reader().await?;
    let base = api_base(ctx, &resolved.row.name);
    let mut out = Map::new();
    for ver in reg.versions(&resolved, None).await? {
        let entry = out.entry(ver.package.clone()).or_insert_with(|| json!({}));
        entry[&ver.version] = json!({
            "location_type": "opscode",
            "location_path": base,
            "download_url": format!("{base}/cookbooks/{}/versions/{}/download", ver.package, ver.version),
            "dependencies": object(&ver.metadata, "dependencies"),
        });
    }
    Ok(Value::Object(out))
}

/// The newest version of every cookbook, newest created first is not needed: sorted by name.
async fn latest_versions(reg: &Registry<'_>, owner: &crate::packages::Resolved) -> Result<Vec<Ver>, Error> {
    let mut latest: Vec<Ver> = Vec::new();
    for ver in reg.versions(owner, None).await? {
        match latest.iter_mut().find(|v| v.package == ver.package) {
            Some(slot) => {
                if compare_versions(&ver.version, &slot.version).is_gt() {
                    *slot = ver;
                }
            }
            None => latest.push(ver),
        }
    }
    latest.sort_by(|a, b| a.package.cmp(&b.package));
    Ok(latest)
}

/// `GET /api/v1/cookbooks` and `GET /api/v1/search`: the cookbooks (`q` filters by name) in pages.
pub async fn search(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    q: &str,
    start: usize,
    items: usize,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Chef, owner);
    let resolved = reg.reader().await?;
    let base = api_base(ctx, &resolved.row.name);
    let needle = q.to_lowercase();
    let all: Vec<Ver> = latest_versions(&reg, &resolved)
        .await?
        .into_iter()
        .filter(|v| needle.is_empty() || v.package.to_lowercase().contains(&needle))
        .collect();
    let total = all.len();
    let page: Vec<Value> = all
        .iter()
        .skip(start)
        .take(items.clamp(1, 100))
        .map(|v| {
            json!({
                "cookbook_name": v.package,
                "cookbook_maintainer": text(&v.metadata, "maintainer"),
                "cookbook_description": text(&v.metadata, "description"),
                "cookbook": format!("{base}/cookbooks/{}", v.package),
            })
        })
        .collect();
    Ok(json!({"start": start, "total": total, "items": page}))
}

/// `GET /api/v1/cookbooks/{name}`.
///
/// Errors: `NotFound`.
pub async fn cookbook(ctx: &Ctx, actor: &Actor, owner: &str, name: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Chef, owner);
    let resolved = reg.reader().await?;
    let base = api_base(ctx, &resolved.row.name);
    let vers = sorted_newest_first(reg.versions(&resolved, Some(name)).await?);
    let latest = vers.first().ok_or(Error::NotFound)?;
    let created = vers
        .iter()
        .map(|v| v.created_at)
        .min()
        .unwrap_or(latest.created_at);
    Ok(json!({
        "name": latest.package,
        "maintainer": text(&latest.metadata, "maintainer"),
        "description": text(&latest.metadata, "description"),
        "category": text(&latest.metadata, "category"),
        "latest_version": format!("{base}/cookbooks/{}/versions/{}", latest.package, latest.version),
        "external_url": text(&latest.metadata, "source_url"),
        "average_rating": null,
        "created_at": rfc3339_millis(created),
        "updated_at": rfc3339_millis(latest.created_at),
        "deprecated": false,
        "versions": vers.iter().map(|v| format!("{base}/cookbooks/{}/versions/{}", v.package, v.version)).collect::<Vec<_>>(),
    }))
}

async fn find_version(
    reg: &Registry<'_>,
    owner: &crate::packages::Resolved,
    name: &str,
    version: &str,
) -> Result<Ver, Error> {
    if version == "latest" {
        return sorted_newest_first(reg.versions(owner, Some(name)).await?)
            .into_iter()
            .next()
            .ok_or(Error::NotFound);
    }
    reg.version(owner, name, version).await
}

/// `GET /api/v1/cookbooks/{name}/versions/{version}` (`latest` is the newest version).
///
/// Errors: `NotFound`.
pub async fn version_info(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Chef, owner);
    let resolved = reg.reader().await?;
    let base = api_base(ctx, &resolved.row.name);
    let ver = find_version(&reg, &resolved, name, version).await?;
    let size = ver.lead().map_or(0, |f| f.size);
    Ok(json!({
        "version": ver.version,
        "file": format!("{base}/cookbooks/{}/versions/{}/download", ver.package, ver.version),
        "license": text(&ver.metadata, "license"),
        "tarball_file_size": size,
        "average_rating": null,
        "created_at": rfc3339_millis(ver.created_at),
        "updated_at": rfc3339_millis(ver.created_at),
        "cookbook": format!("{base}/cookbooks/{}", ver.package),
        "supports": object(&ver.metadata, "platforms"),
        "dependencies": object(&ver.metadata, "dependencies"),
    }))
}

/// Opens the tarball of a version (`latest` is the newest version).
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Chef, owner);
    let resolved = reg.reader().await?;
    let ver = find_version(&reg, &resolved, name, version).await?;
    let file = ver.lead().ok_or(Error::NotFound)?;
    reg.open_in(&resolved, &ver, file).await
}

/// Deletes a cookbook version, or every version when `version` is `None`.
///
/// Errors: `NotFound`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: Option<&str>,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Chef, owner);
    let resolved = reg.writer().await?;
    match version {
        Some(version) => reg.delete_version(&resolved, name, version).await,
        None => reg.delete_package(&resolved, name).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_rb_lines_are_read() {
        let meta = metadata_from_rb(
            "name 'apache2'\nversion '1.2.3'\nmaintainer \"Me\"\ndepends 'logrotate', '>= 1.0'\ndepends 'x'\nsupports 'ubuntu'\n",
        );
        assert_eq!(meta["name"], "apache2");
        assert_eq!(meta["version"], "1.2.3");
        assert_eq!(meta["dependencies"]["logrotate"], ">= 1.0");
        assert_eq!(meta["dependencies"]["x"], ">= 0.0.0");
        assert!(
            valid_version("1.2")
                && valid_version("1.2.3")
                && !valid_version("1")
                && !valid_version("1.2.3.4")
        );
    }
}
