//! Helm (E23.11): a chart repository under `/api/packages/{owner}/helm` (`index.yaml`, chart downloads, and
//! the ChartMuseum-style upload `POST /api/charts` that `helm cm-push` and `curl --form chart=@x.tgz` use).
//!
//! A package is the chart name, a version is the chart version; the file is `{name}-{version}.tgz`. The
//! metadata of a version is the chart's `Chart.yaml` as JSON. `index.yaml` is generated on request.

use serde_json::{Map, Value, json};
use yaml_rust2::{Yaml, YamlLoader};

use super::util::{MAX_MEMBER, compare_versions, multipart, rfc3339_millis, tar_gz_members};
use super::{Put, Registry, Ver, exists, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

fn yaml_to_json(yaml: &Yaml, depth: u32) -> Value {
    if depth > 32 {
        return Value::Null;
    }
    match yaml {
        Yaml::String(s) | Yaml::Real(s) => json!(s),
        Yaml::Integer(i) => json!(i.to_string()),
        Yaml::Boolean(b) => json!(b),
        Yaml::Array(items) => Value::Array(items.iter().map(|i| yaml_to_json(i, depth + 1)).collect()),
        Yaml::Hash(map) => {
            let mut out = Map::new();
            for (k, v) in map {
                let key = match k {
                    Yaml::String(s) | Yaml::Real(s) => s.clone(),
                    Yaml::Integer(i) => i.to_string(),
                    Yaml::Boolean(b) => b.to_string(),
                    _ => continue,
                };
                out.insert(key, yaml_to_json(v, depth + 1));
            }
            Value::Object(out)
        }
        _ => Value::Null,
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.'))
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// The file name of a chart package.
pub fn chart_filename(name: &str, version: &str) -> String {
    format!("{name}-{version}.tgz")
}

/// Stores a chart: the body of `POST /api/charts`.
///
/// Errors: `Invalid` (`body`, `chart`, `name`, `version`), `Conflict` for a version that exists.
pub async fn push(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Helm, owner);
    let resolved = reg.writer().await?;
    let parts = multipart(content_type, body).ok_or_else(|| invalid("body"))?;
    let chart = parts
        .iter()
        .find(|p| p.name == "chart" && !p.data.is_empty())
        .ok_or_else(|| invalid("chart"))?;
    let members = tar_gz_members(
        &chart.data,
        |path| path.split('/').count() == 2 && path.ends_with("/Chart.yaml") && !path.starts_with("./"),
        MAX_MEMBER,
    )
    .filter(|m| !m.is_empty())
    .ok_or_else(|| invalid("chart"))?;
    let text = std::str::from_utf8(&members[0].1).map_err(|_| invalid("chart"))?;
    let docs = YamlLoader::load_from_str(text).map_err(|_| invalid("chart"))?;
    let Some(Value::Object(mut meta)) = docs.first().map(|d| yaml_to_json(d, 0)) else {
        return Err(invalid("chart"));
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
    meta.insert("name".into(), json!(name));
    let staged = StagedBlob::from_bytes(ctx, &chart.data).await?;
    reg.put_staged(
        &resolved,
        Put {
            package: &name,
            version: &version,
            metadata: &Value::Object(meta),
            filename: &chart_filename(&name, &version),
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

fn index_entry(base: &str, ver: &Ver) -> Value {
    let mut entry = ver.metadata.as_object().cloned().unwrap_or_default();
    entry.insert("name".into(), json!(ver.package));
    entry.insert("version".into(), json!(ver.version));
    entry
        .entry("apiVersion".to_owned())
        .or_insert_with(|| json!("v1"));
    entry.insert("created".into(), json!(rfc3339_millis(ver.created_at)));
    if let Some(file) = ver.lead() {
        entry.insert("digest".into(), json!(file.sha256));
        entry.insert("urls".into(), json!([format!("{base}/{}", file.name)]));
    }
    Value::Object(entry)
}

/// `index.yaml`.
pub async fn index_yaml(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Helm, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, None).await?;
    vers.sort_by(|a, b| {
        a.package
            .cmp(&b.package)
            .then_with(|| compare_versions(&b.version, &a.version))
    });
    let base = registry_url(ctx, &resolved.row.name, "helm");
    let mut out = String::from("apiVersion: v1\nentries:\n");
    if vers.is_empty() {
        out.clear();
        out.push_str("apiVersion: v1\nentries: {}\n");
    }
    let mut current: Option<&str> = None;
    for v in &vers {
        if current != Some(v.package.as_str()) {
            out.push_str(&format!("  {}:\n", json!(v.package)));
            current = Some(&v.package);
        }
        out.push_str(&format!("  - {}\n", index_entry(&base, v)));
    }
    out.push_str(&format!("generated: \"{}\"\n", rfc3339_millis(ctx.now())));
    Ok(out)
}

/// Opens a chart package by file name.
///
/// Errors: `NotFound`.
pub async fn download(ctx: &Ctx, actor: &Actor, owner: &str, filename: &str) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Helm, owner);
    let resolved = reg.reader().await?;
    let lower = filename.to_lowercase();
    let vers = reg.versions(&resolved, None).await?;
    let ver = vers
        .iter()
        .find(|v| v.files.iter().any(|f| f.lower_name == lower))
        .ok_or(Error::NotFound)?;
    reg.download(&resolved, &ver.package, &ver.version, filename, "")
        .await
}

/// Deletes a chart version (`DELETE /api/charts/{name}/{version}`).
pub async fn delete(ctx: &Ctx, actor: &Actor, owner: &str, name: &str, version: &str) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Helm, owner);
    let resolved = reg.writer().await?;
    reg.delete_version(&resolved, name, version).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_yaml_becomes_json_with_string_versions() {
        let docs =
            YamlLoader::load_from_str("apiVersion: v2\nname: web\nversion: 1.0\nkeywords: [a, b]\n").unwrap();
        let v = yaml_to_json(&docs[0], 0);
        assert_eq!(v["version"], "1.0");
        assert_eq!(v["keywords"], json!(["a", "b"]));
    }
}
