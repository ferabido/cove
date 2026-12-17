//! PyPI (E23.7): the legacy upload API `twine` uses and the simple repository API (PEP 503) `pip` reads, under
//! `/api/packages/{owner}/pypi`.
//!
//! Package names are stored normalized (PEP 503: lowercase, runs of `-_.` become `-`). A version holds the
//! files of a release (sdist, wheels); the descriptive fields of the first upload are its metadata.

use serde_json::{Map, Value, json};

use super::util::{Part, multipart, xml_escape};
use super::{Put, Registry, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::PackageType;
use crate::packages::blobs::{Existing, StagedBlob};

/// PEP 503 normalization of a project name.
pub fn normalize(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut separator = false;
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            separator = true;
        } else {
            if separator && !out.is_empty() {
                out.push('-');
            }
            separator = false;
            out.extend(c.to_lowercase());
        }
    }
    out
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+' | b'!'))
}

fn valid_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

fn text(parts: &[Part], name: &str) -> Option<String> {
    parts
        .iter()
        .find(|p| p.name == name && p.filename.is_none())
        .map(|p| String::from_utf8_lossy(&p.data).trim().to_owned())
        .filter(|t| !t.is_empty())
}

/// Stores the file of a `POST` of `twine upload`.
///
/// Errors: `Invalid` (a body that is no upload, names, a digest that does not match), `Conflict` for a file
/// that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pypi, owner);
    let resolved = reg.writer().await?;
    let parts = multipart(content_type, body).ok_or_else(|| invalid("body"))?;
    let name = text(&parts, "name")
        .filter(|n| valid_name(n))
        .ok_or_else(|| invalid("name"))?;
    let version = text(&parts, "version")
        .filter(|v| valid_version(v))
        .ok_or_else(|| invalid("version"))?;
    let file = parts
        .iter()
        .find(|p| p.name == "content" && p.filename.is_some())
        .ok_or_else(|| invalid("content"))?;
    let filename = file
        .filename
        .as_deref()
        .map(|f| f.rsplit(['/', '\\']).next().unwrap_or(f))
        .filter(|f| valid_filename(f))
        .ok_or_else(|| invalid("filename"))?;
    let staged = StagedBlob::from_bytes(ctx, &file.data).await?;
    if let Some(digest) = text(&parts, "sha256_digest")
        && !digest.eq_ignore_ascii_case(&staged.sha256)
    {
        return Err(invalid("sha256_digest"));
    }
    if let Some(digest) = text(&parts, "md5_digest")
        && !digest.eq_ignore_ascii_case(&staged.md5)
    {
        return Err(invalid("md5_digest"));
    }
    let mut meta = Map::new();
    for key in [
        "summary",
        "description",
        "description_content_type",
        "author",
        "author_email",
        "license",
        "home_page",
        "requires_python",
        "keywords",
        "metadata_version",
    ] {
        if let Some(value) = text(&parts, key) {
            meta.insert(key.to_owned(), json!(value));
        }
    }
    let requires: Vec<String> = parts
        .iter()
        .filter(|p| p.name == "requires_dist" && p.filename.is_none())
        .map(|p| String::from_utf8_lossy(&p.data).trim().to_owned())
        .collect();
    meta.insert("requires_dist".into(), json!(requires));
    let normalized = normalize(&name);
    let content_type = "application/octet-stream";
    reg.put_staged(
        &resolved,
        Put {
            package: &normalized,
            version: &version,
            metadata: &Value::Object(meta),
            filename,
            key: "",
            content_type,
            lead: true,
            existing: Existing::Conflict,
        },
        &staged,
    )
    .await?;
    Ok(())
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html>\n<head>\n<meta name=\"pypi:repository-version\" content=\"1.0\">\n<title>{t}</title>\n</head>\n<body>\n<h1>{t}</h1>\n{body}</body>\n</html>\n",
        t = xml_escape(title)
    )
}

/// The simple index page of a project (`GET /simple/{project}/`).
///
/// Errors: `NotFound`.
pub async fn simple_project(ctx: &Ctx, actor: &Actor, owner: &str, project: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pypi, owner);
    let resolved = reg.reader().await?;
    let normalized = normalize(project);
    let mut vers = reg.versions(&resolved, Some(&normalized)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by(|a, b| super::util::compare_versions(&a.version, &b.version));
    let base = registry_url(ctx, &resolved.row.name, "pypi");
    let mut links = String::new();
    for v in &vers {
        let requires = v
            .metadata
            .get("requires_python")
            .and_then(Value::as_str)
            .map(|r| format!(" data-requires-python=\"{}\"", xml_escape(r)))
            .unwrap_or_default();
        let mut files: Vec<_> = v.files.iter().collect();
        files.sort_by(|a, b| a.name.cmp(&b.name));
        for f in files {
            links.push_str(&format!(
                "<a href=\"{base}/files/{}/{}/{}#sha256={}\"{requires}>{}</a><br>\n",
                super::util::encode_path(&v.package),
                super::util::encode_path(&v.version),
                super::util::encode_path(&f.name),
                f.sha256,
                xml_escape(&f.name)
            ));
        }
    }
    Ok(page(&format!("Links for {normalized}"), &links))
}

/// The root simple page: every project of the owner.
pub async fn simple_root(ctx: &Ctx, actor: &Actor, owner: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pypi, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, None).await?;
    let mut names: Vec<String> = vers.into_iter().map(|v| v.package).collect();
    names.sort();
    names.dedup();
    let base = registry_url(ctx, &resolved.row.name, "pypi");
    let links: String = names
        .iter()
        .map(|n| format!("<a href=\"{base}/simple/{0}/\">{0}</a><br>\n", xml_escape(n)))
        .collect();
    Ok(page("Simple index", &links))
}

/// Opens a release file.
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    project: &str,
    version: &str,
    filename: &str,
) -> Result<crate::packages::FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Pypi, owner);
    let resolved = reg.reader().await?;
    reg.download(&resolved, &normalize(project), version, filename, "")
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_normalized() {
        assert_eq!(normalize("Foo_Bar.baz--Qux"), "foo-bar-baz-qux");
        assert_eq!(normalize("simple"), "simple");
        assert!(valid_filename("a-1.0-py3-none-any.whl"));
        assert!(!valid_filename("../x"));
    }
}
