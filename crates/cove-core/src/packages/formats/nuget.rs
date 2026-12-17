//! NuGet (E23.9): a NuGet v3 feed under `/api/packages/{owner}/nuget` with the service index, push
//! (`dotnet nuget push`, `nuget push`), the flat container (restore), registrations and search.
//!
//! A package is its id; versions are stored in the normalized form NuGet uses in URLs (no leading zeros, three
//! numeric parts, no build metadata, lowercase). A version has two files: `{id}.{version}.nupkg` and
//! `{id}.nuspec`, both with lowercase names.

use serde_json::{Value, json};

use super::util::{MAX_MEMBER, Zip, compare_versions, is_prerelease, multipart, parse_xml, rfc3339_millis};
use super::{Put, Registry, Ver, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

/// The normalized form of a version, `None` for a text that is no NuGet version.
pub fn normalize_version(version: &str) -> Option<String> {
    let version = version.trim();
    let without_meta = version.split('+').next()?;
    let (core, pre) = match without_meta.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_meta, None),
    };
    let mut parts: Vec<u64> = core.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    while parts.len() < 3 {
        parts.push(0);
    }
    if parts.len() == 4 && parts[3] == 0 {
        parts.pop();
    }
    let mut out = parts.iter().map(u64::to_string).collect::<Vec<_>>().join(".");
    if let Some(pre) = pre {
        if pre.is_empty()
            || !pre
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return None;
        }
        out.push('-');
        out.push_str(&pre.to_lowercase());
    }
    Some(out)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The service index of the feed.
pub async fn service_index(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.reader().await?;
    let base = registry_url(ctx, &resolved.row.name, "nuget");
    let resource = |path: &str, kind: &str| json!({"@id": format!("{base}{path}"), "@type": kind});
    Ok(json!({"version": "3.0.0", "resources": [
        resource("", "PackagePublish/2.0.0"),
        resource("/query", "SearchQueryService"),
        resource("/query", "SearchQueryService/3.0.0-beta"),
        resource("/query", "SearchQueryService/3.0.0-rc"),
        resource("/registration", "RegistrationsBaseUrl"),
        resource("/registration", "RegistrationsBaseUrl/3.0.0-beta"),
        resource("/registration", "RegistrationsBaseUrl/3.0.0-rc"),
        resource("/registration", "RegistrationsBaseUrl/3.6.0"),
        resource("/package", "PackageBaseAddress/3.0.0"),
    ]}))
}

struct Nuspec {
    id: String,
    version: String,
    metadata: Value,
}

fn read_nuspec(nuspec: &str) -> Option<Nuspec> {
    let root = parse_xml(nuspec)?;
    let meta = root.child("metadata")?;
    let id = meta.child_text("id").filter(|i| valid_id(i))?;
    let version = normalize_version(&meta.child_text("version")?)?;
    let group_of = |node: &super::util::Node| -> Vec<Value> {
        node.all("dependency")
            .filter_map(|d| Some(json!({"id": d.attr("id")?, "range": d.attr("version").unwrap_or("")})))
            .collect()
    };
    let mut groups: Vec<Value> = Vec::new();
    if let Some(deps) = meta.child("dependencies") {
        for group in deps.all("group") {
            groups.push(json!({
                "target_framework": group.attr("targetFramework").unwrap_or(""),
                "dependencies": group_of(group),
            }));
        }
        let direct = group_of(deps);
        if !direct.is_empty() {
            groups.push(json!({"target_framework": "", "dependencies": direct}));
        }
    }
    let tags: Vec<String> = meta
        .child_text("tags")
        .map(|t| t.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    let authors: Vec<String> = meta
        .child_text("authors")
        .map(|a| {
            a.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let license_expression = meta
        .child("license")
        .filter(|l| l.attr("type") == Some("expression"))
        .map(|l| l.text.trim().to_owned());
    Some(Nuspec {
        metadata: json!({
            "id": id,
            "version": version,
            "authors": authors,
            "description": meta.child_text("description"),
            "title": meta.child_text("title"),
            "summary": meta.child_text("summary"),
            "project_url": meta.child_text("projectUrl"),
            "license_url": meta.child_text("licenseUrl"),
            "license_expression": license_expression,
            "icon_url": meta.child_text("iconUrl"),
            "release_notes": meta.child_text("releaseNotes"),
            "copyright": meta.child_text("copyright"),
            "tags": tags,
            "require_license_acceptance": meta.child_text("requireLicenseAcceptance").is_some_and(|v| v == "true"),
            "dependency_groups": groups,
        }),
        id,
        version,
    })
}

/// Pushes a package: the body of `PUT {PackagePublish}`.
///
/// Errors: `Invalid` for a body that holds no package or one without a valid nuspec; `Conflict` for a
/// version that exists.
pub async fn push(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.writer().await?;
    let parts = multipart(content_type, body).ok_or_else(|| invalid("body"))?;
    let package = parts
        .iter()
        .find(|p| !p.data.is_empty())
        .ok_or_else(|| invalid("package"))?;
    let zip = Zip::open(&package.data).ok_or_else(|| invalid("package"))?;
    let entry = zip
        .entries
        .iter()
        .find(|e| e.name.ends_with(".nuspec") && !e.name.contains('/'))
        .ok_or_else(|| invalid("nuspec"))?;
    let nuspec_bytes = zip.read(entry, MAX_MEMBER).ok_or_else(|| invalid("nuspec"))?;
    let spec = std::str::from_utf8(&nuspec_bytes)
        .ok()
        .and_then(|t| read_nuspec(t.trim_start_matches('\u{feff}')))
        .ok_or_else(|| invalid("nuspec"))?;
    if reg.version(&resolved, &spec.id, &spec.version).await.is_ok() {
        return Err(exists());
    }
    let lower_id = spec.id.to_lowercase();
    let nupkg = StagedBlob::from_bytes(ctx, &package.data).await?;
    reg.put_staged(
        &resolved,
        Put {
            package: &spec.id,
            version: &spec.version,
            metadata: &spec.metadata,
            filename: &format!("{lower_id}.{}.nupkg", spec.version),
            key: "",
            content_type: "application/octet-stream",
            lead: true,
            existing: Existing::Conflict,
        },
        &nupkg,
    )
    .await?;
    reg.put(
        &resolved,
        Put {
            package: &spec.id,
            version: &spec.version,
            metadata: &spec.metadata,
            filename: &format!("{lower_id}.nuspec"),
            key: "",
            content_type: "text/xml",
            lead: false,
            existing: Existing::Keep,
        },
        &nuspec_bytes,
    )
    .await?;
    Ok(())
}

fn sorted(mut vers: Vec<Ver>) -> Vec<Ver> {
    vers.sort_by(|a, b| compare_versions(&a.version, &b.version));
    vers
}

/// The versions of a package for the flat container (`/package/{id}/index.json`).
pub async fn versions(ctx: &Ctx, actor: &Actor, owner: &str, id: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.reader().await?;
    let vers = sorted(reg.versions(&resolved, Some(id)).await?);
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(json!({"versions": vers.iter().map(|v| v.version.to_lowercase()).collect::<Vec<_>>()}))
}

/// Opens `{id}.{version}.nupkg` or `{id}.nuspec`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    id: &str,
    version: &str,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.reader().await?;
    let version = normalize_version(version).ok_or(Error::NotFound)?;
    reg.download(&resolved, id, &version, filename, "").await
}

fn leaf(base: &str, ver: &Ver) -> Value {
    let id_lower = ver.package.to_lowercase();
    let version = ver.version.to_lowercase();
    let content = format!("{base}/package/{id_lower}/{version}/{id_lower}.{version}.nupkg");
    let registration = format!("{base}/registration/{id_lower}/index.json");
    let m = &ver.metadata;
    let groups: Vec<Value> = m
        .get("dependency_groups")
        .and_then(Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .map(|g| {
                    let deps: Vec<Value> = g
                        .get("dependencies")
                        .and_then(Value::as_array)
                        .map(|d| {
                            d.iter()
                                .map(|d| {
                                    let dep = d.get("id").and_then(Value::as_str).unwrap_or_default();
                                    json!({
                                        "@type": "PackageDependency",
                                        "id": dep,
                                        "range": d.get("range").cloned().unwrap_or(json!("")),
                                        "registration": format!("{base}/registration/{}/index.json", dep.to_lowercase()),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    json!({
                        "@type": "PackageDependencyGroup",
                        "targetFramework": g.get("target_framework").cloned().unwrap_or(json!("")),
                        "dependencies": deps,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let text = |key: &str| m.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    let leaf_url = format!("{base}/registration/{id_lower}/{version}.json");
    json!({
        "@id": leaf_url,
        "@type": "Package",
        "commitTimeStamp": rfc3339_millis(ver.created_at),
        "catalogEntry": {
            "@id": leaf_url,
            "@type": "PackageDetails",
            "authors": m.get("authors").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
            "dependencyGroups": groups,
            "description": text("description"),
            "iconUrl": text("icon_url"),
            "id": ver.package,
            "licenseExpression": text("license_expression"),
            "licenseUrl": text("license_url"),
            "listed": true,
            "packageContent": content,
            "projectUrl": text("project_url"),
            "published": rfc3339_millis(ver.created_at),
            "requireLicenseAcceptance": m.get("require_license_acceptance").cloned().unwrap_or(json!(false)),
            "summary": text("summary"),
            "tags": m.get("tags").cloned().unwrap_or(json!([])),
            "title": text("title"),
            "version": ver.version,
        },
        "packageContent": content,
        "registration": registration,
    })
}

/// The registration index of a package.
pub async fn registration_index(ctx: &Ctx, actor: &Actor, owner: &str, id: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.reader().await?;
    let vers = sorted(reg.versions(&resolved, Some(id)).await?);
    let (Some(first), Some(last)) = (vers.first(), vers.last()) else {
        return Err(Error::NotFound);
    };
    let base = registry_url(ctx, &resolved.row.name, "nuget");
    let id_lower = first.package.to_lowercase();
    Ok(json!({
        "@id": format!("{base}/registration/{id_lower}/index.json"),
        "count": 1,
        "items": [{
            "@id": format!("{base}/registration/{id_lower}/index.json#page"),
            "count": vers.len(),
            "lower": first.version,
            "upper": last.version,
            "items": vers.iter().map(|v| leaf(&base, v)).collect::<Vec<_>>(),
        }],
    }))
}

/// One registration leaf.
pub async fn registration_leaf(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    id: &str,
    version: &str,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.reader().await?;
    let version = normalize_version(version).ok_or(Error::NotFound)?;
    let ver = reg.version(&resolved, id, &version).await?;
    let base = registry_url(ctx, &resolved.row.name, "nuget");
    Ok(leaf(&base, &ver))
}

/// The search service.
pub async fn search(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    query: &str,
    skip: usize,
    take: usize,
    prerelease: bool,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.reader().await?;
    let vers = sorted(reg.versions(&resolved, None).await?);
    let base = registry_url(ctx, &resolved.row.name, "nuget");
    let needle = query.to_lowercase();
    let mut ids: Vec<String> = vers.iter().map(|v| v.package.clone()).collect();
    ids.sort_by_key(|i| i.to_lowercase());
    ids.dedup();
    let matching: Vec<&String> = ids
        .iter()
        .filter(|id| {
            needle.is_empty()
                || id.to_lowercase().contains(&needle)
                || vers.iter().any(|v| {
                    &v.package == *id
                        && v.metadata.get("tags").and_then(Value::as_array).is_some_and(|t| {
                            t.iter()
                                .filter_map(Value::as_str)
                                .any(|t| t.to_lowercase() == needle)
                        })
                })
        })
        .collect();
    let data: Vec<Value> = matching
        .iter()
        .skip(skip)
        .take(take.clamp(1, 100))
        .filter_map(|id| {
            let mine: Vec<&Ver> = vers.iter().filter(|v| &v.package == *id).collect();
            let visible: Vec<&&Ver> = mine.iter().filter(|v| prerelease || !is_prerelease(&v.version)).collect();
            let newest = visible.last()?;
            let l = leaf(&base, newest);
            let entry = &l["catalogEntry"];
            Some(json!({
                "@id": l["registration"],
                "@type": "Package",
                "registration": l["registration"],
                "id": newest.package,
                "version": newest.version,
                "description": entry["description"],
                "summary": entry["summary"],
                "title": entry["title"],
                "iconUrl": entry["iconUrl"],
                "licenseUrl": entry["licenseUrl"],
                "projectUrl": entry["projectUrl"],
                "tags": entry["tags"],
                "authors": newest.metadata.get("authors").cloned().unwrap_or(json!([])),
                "totalDownloads": mine.iter().map(|v| v.downloads).sum::<i64>(),
                "verified": false,
                "versions": visible.iter().map(|v| json!({
                    "version": v.version,
                    "downloads": v.downloads,
                    "@id": format!("{base}/registration/{}/{}.json", v.package.to_lowercase(), v.version.to_lowercase()),
                })).collect::<Vec<_>>(),
            }))
        })
        .collect();
    Ok(json!({"totalHits": matching.len(), "data": data}))
}

/// Deletes a version (`DELETE /{id}/{version}`).
pub async fn delete(ctx: &Ctx, actor: &Actor, owner: &str, id: &str, version: &str) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Nuget, owner);
    let resolved = reg.writer().await?;
    let version = normalize_version(version).ok_or(Error::NotFound)?;
    reg.delete_version(&resolved, id, &version).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_normalized() {
        assert_eq!(normalize_version("1.0").as_deref(), Some("1.0.0"));
        assert_eq!(normalize_version("01.02.03.0").as_deref(), Some("1.2.3"));
        assert_eq!(normalize_version("1.2.3.4").as_deref(), Some("1.2.3.4"));
        assert_eq!(
            normalize_version("1.0.0-Beta.1+abc").as_deref(),
            Some("1.0.0-beta.1")
        );
        assert_eq!(normalize_version("x"), None);
    }

    #[test]
    fn a_nuspec_is_read() {
        let xml = r#"<?xml version="1.0"?><package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd"><metadata><id>My.Lib</id><version>1.0</version><authors>A, B</authors><description>d</description><tags>x y</tags><dependencies><group targetFramework="net8.0"><dependency id="Other" version="[1.0,)"/></group></dependencies></metadata></package>"#;
        let spec = read_nuspec(xml).unwrap();
        assert_eq!(spec.id, "My.Lib");
        assert_eq!(spec.version, "1.0.0");
        assert_eq!(spec.metadata["authors"], json!(["A", "B"]));
        assert_eq!(
            spec.metadata["dependency_groups"][0]["dependencies"][0]["id"],
            "Other"
        );
    }
}
