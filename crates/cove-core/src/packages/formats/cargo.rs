//! Cargo (E23.6): a registry with the sparse index protocol and the web API (`cargo publish`, `yank`,
//! `search`, downloads) under `/api/packages/{owner}/cargo`.
//!
//! The registry URL for clients is `sparse+{base}/api/packages/{owner}/cargo/`. Each version is the file
//! `{name}-{version}.crate`; the metadata of the version is what `cargo publish` sent plus the checksum and
//! the yanked flag. The index of a crate is rebuilt from the metadata of its versions on every request.

use serde_json::{Map, Value, json};

use super::{Put, Registry, Ver, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::PackageType;
use crate::packages::blobs::Existing;

/// Whether a crate name is valid: a letter first, then letters, digits, `-` and `_`; up to 64 bytes.
pub fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// The `config.json` of the registry.
///
/// Errors: `NotFound`, `Unauthenticated`.
pub async fn config(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cargo, owner);
    let resolved = reg.reader().await?;
    let base = registry_url(ctx, &resolved.row.name, "cargo");
    Ok(json!({"dl": format!("{base}/api/v1/crates"), "api": base}))
}

/// Splits the body of `PUT /api/v1/crates/new`: a length-prefixed JSON document and a length-prefixed crate.
fn split(body: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = usize::try_from(u32::from_le_bytes(body.get(..4)?.try_into().ok()?)).ok()?;
    let json = body.get(4..4usize.checked_add(n)?)?;
    let rest = body.get(4 + n..)?;
    let m = usize::try_from(u32::from_le_bytes(rest.get(..4)?.try_into().ok()?)).ok()?;
    let krate = rest.get(4..4usize.checked_add(m)?)?;
    (rest.len() == 4 + m).then_some((json, krate))
}

/// Publishes a crate (`cargo publish`).
///
/// Errors: `Invalid` for a bad body, name or version; `Conflict` for a version that exists.
pub async fn publish(ctx: &Ctx, actor: &Actor, owner: &str, body: &[u8]) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cargo, owner);
    let resolved = reg.writer().await?;
    let (head, krate) = split(body).ok_or_else(|| invalid("body"))?;
    let mut meta: Map<String, Value> = serde_json::from_slice(head).map_err(|_| invalid("body"))?;
    let name = meta
        .get("name")
        .and_then(Value::as_str)
        .filter(|n| valid_name(n))
        .ok_or_else(|| invalid("name"))?
        .to_owned();
    let version = meta
        .get("vers")
        .and_then(Value::as_str)
        .filter(|v| valid_version(v))
        .ok_or_else(|| invalid("vers"))?
        .to_owned();
    if krate.is_empty() {
        return Err(invalid("crate"));
    }
    if reg.version(&resolved, &name, &version).await.is_ok() {
        return Err(exists());
    }
    let staged = crate::packages::StagedBlob::from_bytes(ctx, krate).await?;
    meta.insert("cksum".into(), json!(staged.sha256));
    meta.insert("yanked".into(), json!(false));
    let filename = format!("{name}-{version}.crate");
    reg.put_staged(
        &resolved,
        Put {
            package: &name,
            version: &version,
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
    Ok(json!({"warnings": {"invalid_categories": [], "invalid_badges": [], "other": []}}))
}

fn dependency(dep: &Value) -> Value {
    let real = dep.get("name").cloned().unwrap_or(Value::Null);
    let alias = dep
        .get("explicit_name_in_toml")
        .filter(|v| v.is_string())
        .cloned();
    let (name, package) = match alias {
        Some(alias) => (alias, real),
        None => (real, Value::Null),
    };
    json!({
        "name": name,
        "req": dep.get("version_req").cloned().unwrap_or(json!("*")),
        "features": dep.get("features").cloned().unwrap_or(json!([])),
        "optional": dep.get("optional").cloned().unwrap_or(json!(false)),
        "default_features": dep.get("default_features").cloned().unwrap_or(json!(true)),
        "target": dep.get("target").cloned().unwrap_or(Value::Null),
        "kind": dep.get("kind").cloned().unwrap_or(json!("normal")),
        "registry": dep.get("registry").cloned().unwrap_or(Value::Null),
        "package": package,
    })
}

fn index_entry(ver: &Ver) -> Value {
    let meta = &ver.metadata;
    let deps: Vec<Value> = meta
        .get("deps")
        .and_then(Value::as_array)
        .map(|d| d.iter().map(dependency).collect())
        .unwrap_or_default();
    let mut entry = Map::new();
    entry.insert("name".into(), json!(ver.package));
    entry.insert("vers".into(), json!(ver.version));
    entry.insert("deps".into(), Value::Array(deps));
    entry.insert("cksum".into(), meta.get("cksum").cloned().unwrap_or(Value::Null));
    entry.insert(
        "features".into(),
        meta.get("features").cloned().unwrap_or(json!({})),
    );
    entry.insert(
        "yanked".into(),
        meta.get("yanked").cloned().unwrap_or(json!(false)),
    );
    entry.insert("links".into(), meta.get("links").cloned().unwrap_or(Value::Null));
    if let Some(f2) = meta
        .get("features2")
        .filter(|f| f.as_object().is_some_and(|o| !o.is_empty()))
    {
        entry.insert("features2".into(), f2.clone());
        entry.insert("v".into(), json!(2));
    } else {
        entry.insert("v".into(), json!(1));
    }
    if let Some(rv) = meta.get("rust_version").filter(|v| v.is_string()) {
        entry.insert("rust_version".into(), rv.clone());
    }
    Value::Object(entry)
}

/// The sparse index file of a crate: one JSON line per version, oldest first.
///
/// Errors: `NotFound`.
pub async fn index(ctx: &Ctx, actor: &Actor, owner: &str, name: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cargo, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, Some(name)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by_key(|v| (v.created_at, v.version.clone()));
    let mut out = String::new();
    for v in &vers {
        out.push_str(&index_entry(v).to_string());
        out.push('\n');
    }
    Ok(out)
}

/// Opens a `.crate` file.
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
) -> Result<crate::packages::FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cargo, owner);
    let resolved = reg.reader().await?;
    let ver = reg.version(&resolved, name, version).await?;
    let file = ver.lead().ok_or(Error::NotFound)?.clone();
    reg.open_in(&resolved, &ver, &file).await
}

/// Yanks or un-yanks a version.
///
/// Errors: `NotFound`, `Forbidden`.
pub async fn set_yanked(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
    yanked: bool,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cargo, owner);
    let resolved = reg.writer().await?;
    let ver = reg.version(&resolved, name, version).await?;
    let mut meta = ver.metadata.as_object().cloned().unwrap_or_default();
    meta.insert("yanked".into(), json!(yanked));
    reg.set_metadata(&resolved, name, version, &Value::Object(meta))
        .await
}

/// `GET /api/v1/crates?q=`.
pub async fn search(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    text: &str,
    per_page: usize,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cargo, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, None).await?;
    let needle = text.to_lowercase();
    let mut best: Vec<&Ver> = Vec::new();
    for v in &vers {
        match best.iter_mut().find(|b| b.package == v.package) {
            Some(slot) => {
                if super::util::compare_versions(&v.version, &slot.version).is_gt() {
                    *slot = v;
                }
            }
            None => best.push(v),
        }
    }
    best.sort_by(|a, b| a.package.cmp(&b.package));
    let hits: Vec<&&Ver> = best
        .iter()
        .filter(|v| needle.is_empty() || v.package.to_lowercase().contains(&needle))
        .collect();
    let crates: Vec<Value> = hits
        .iter()
        .take(per_page.clamp(1, 100))
        .map(|v| {
            json!({
                "name": v.package,
                "max_version": v.version,
                "description": v.metadata.get("description").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    Ok(json!({"crates": crates, "meta": {"total": hits.len()}}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_are_split_and_names_checked() {
        let mut body = Vec::new();
        body.extend_from_slice(&2_u32.to_le_bytes());
        body.extend_from_slice(b"{}");
        body.extend_from_slice(&3_u32.to_le_bytes());
        body.extend_from_slice(b"abc");
        assert_eq!(split(&body), Some((b"{}".as_slice(), b"abc".as_slice())));
        body.push(0);
        assert!(split(&body).is_none());
        assert!(valid_name("serde_json"));
        assert!(!valid_name("1abc"));
        assert!(!valid_name("a/b"));
    }

    #[test]
    fn dependencies_use_the_alias_as_name() {
        let dep = dependency(&json!({"name": "real", "version_req": "^1", "explicit_name_in_toml": "alias"}));
        assert_eq!(dep["name"], "alias");
        assert_eq!(dep["package"], "real");
        assert_eq!(dep["req"], "^1");
    }
}
