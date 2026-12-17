//! Maven (E23.8): a repository under `/api/packages/{owner}/maven/{group path}/{artifact}/{version}/{file}`
//! for `mvn deploy`, Gradle and every client that speaks the repository layout.
//!
//! A package is `{groupId}:{artifactId}`, a version is the version directory, its files are what was
//! uploaded. Checksum files (`.md5`, `.sha1`, `.sha256`, `.sha512`) are accepted and ignored on upload and
//! computed from the stored file on download; `maven-metadata.xml` (artifact level, and version level for
//! snapshots) is generated and an uploaded one is ignored.

use serde_json::{Value, json};
use sha2::Digest;

use super::util::{compact, compare_versions, parse_xml, xml_escape};
use super::{Put, Registry, exists, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::Existing;
use crate::packages::{FileDownload, PackageType};

const CHECKSUMS: [&str; 4] = ["md5", "sha1", "sha256", "sha512"];

/// What a repository path names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A file of a version.
    File {
        /// `groupId:artifactId`.
        package: String,
        /// The version directory.
        version: String,
        /// The file name.
        filename: String,
    },
    /// The checksum of a file of a version.
    Checksum {
        /// `groupId:artifactId`.
        package: String,
        /// The version directory.
        version: String,
        /// The name of the file the checksum is of.
        filename: String,
        /// `md5`, `sha1`, `sha256` or `sha512`.
        algorithm: String,
    },
    /// `maven-metadata.xml` of an artifact (`version` `None`) or of a snapshot version, optionally a checksum.
    Metadata {
        /// `groupId:artifactId`.
        package: String,
        /// The snapshot version.
        version: Option<String>,
        /// The checksum algorithm, when the path is a checksum of the metadata.
        algorithm: Option<String>,
    },
}

fn segment_ok(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 255
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// Reads a repository path (without leading slash).
pub fn parse_path(path: &str) -> Option<Target> {
    let segments: Vec<&str> = path.split('/').collect();
    if segments.iter().any(|s| !segment_ok(s)) {
        return None;
    }
    let n = segments.len();
    let filename = segments[n - 1];
    let algorithm_of = |name: &str| -> Option<(String, String)> {
        let (stem, ext) = name.rsplit_once('.')?;
        CHECKSUMS
            .contains(&ext)
            .then(|| (stem.to_owned(), ext.to_owned()))
    };
    if let Some(base) = Some(filename).filter(|f| f.starts_with("maven-metadata.xml")) {
        let algorithm = match base {
            "maven-metadata.xml" => None,
            other => {
                let (stem, alg) = algorithm_of(other)?;
                (stem == "maven-metadata.xml").then_some(())?;
                Some(alg)
            }
        };
        let dir = &segments[..n - 1];
        if dir.len() >= 3 && dir[dir.len() - 1].ends_with("-SNAPSHOT") {
            let artifact = dir[dir.len() - 2];
            return Some(Target::Metadata {
                package: format!("{}:{artifact}", dir[..dir.len() - 2].join(".")),
                version: Some(dir[dir.len() - 1].to_owned()),
                algorithm,
            });
        }
        if dir.len() >= 2 {
            let artifact = dir[dir.len() - 1];
            return Some(Target::Metadata {
                package: format!("{}:{artifact}", dir[..dir.len() - 1].join(".")),
                version: None,
                algorithm,
            });
        }
        return None;
    }
    if n < 4 {
        return None;
    }
    let version = segments[n - 2].to_owned();
    let artifact = segments[n - 3];
    let package = format!("{}:{artifact}", segments[..n - 3].join("."));
    if let Some((stem, algorithm)) = algorithm_of(filename)
        && !stem.is_empty()
    {
        return Some(Target::Checksum {
            package,
            version,
            filename: stem,
            algorithm,
        });
    }
    Some(Target::File {
        package,
        version,
        filename: filename.to_owned(),
    })
}

/// What a `GET` answers with.
pub enum Served {
    /// A stored file.
    File(FileDownload),
    /// A generated text with its media type.
    Text(Vec<u8>, &'static str),
}

impl std::fmt::Debug for Served {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(d) => write!(f, "File({})", d.file.name),
            Self::Text(t, _) => write!(f, "Text({} bytes)", t.len()),
        }
    }
}

/// `PUT` of a repository path.
///
/// Errors: `Invalid` for a path that is no repository path, `Conflict` for a file that exists.
pub async fn put(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    path: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Maven, owner);
    let resolved = reg.writer().await?;
    match parse_path(path).ok_or_else(|| invalid("path"))? {
        // Generated and computed by the server.
        Target::Checksum { .. } | Target::Metadata { .. } => Ok(()),
        Target::File {
            package,
            version,
            filename,
        } => {
            let is_pom = filename.ends_with(".pom");
            let metadata = if is_pom {
                pom_metadata(&package, body)
            } else {
                json!({})
            };
            let existing = reg.version(&resolved, &package, &version).await.ok();
            if existing
                .as_ref()
                .is_some_and(|v| v.file(&filename.to_lowercase(), "").is_some())
            {
                return Err(exists());
            }
            let content_type = content_type
                .filter(|t| !t.is_empty() && t.len() < 128 && !t.contains(['\r', '\n']))
                .unwrap_or("application/octet-stream");
            reg.put(
                &resolved,
                Put {
                    package: &package,
                    version: &version,
                    metadata: &metadata,
                    filename: &filename,
                    key: "",
                    content_type,
                    lead: filename.ends_with(".jar") || filename.ends_with(".pom"),
                    existing: Existing::Conflict,
                },
                body,
            )
            .await?;
            if is_pom && existing.is_some() {
                reg.set_metadata(&resolved, &package, &version, &metadata).await?;
            }
            Ok(())
        }
    }
}

fn pom_metadata(package: &str, pom: &[u8]) -> Value {
    let (group, artifact) = package.split_once(':').unwrap_or((package, ""));
    let mut meta = json!({"group_id": group, "artifact_id": artifact});
    let Some(root) = std::str::from_utf8(pom).ok().and_then(parse_xml) else {
        return meta;
    };
    for (key, tag) in [("name", "name"), ("description", "description"), ("url", "url")] {
        if let Some(text) = root.child_text(tag) {
            meta[key] = json!(text);
        }
    }
    if let Some(deps) = root.child("dependencies") {
        let list: Vec<Value> = deps
            .all("dependency")
            .map(|d| {
                json!({
                    "group_id": d.child_text("groupId"),
                    "artifact_id": d.child_text("artifactId"),
                    "version": d.child_text("version"),
                })
            })
            .collect();
        meta["dependencies"] = json!(list);
    }
    meta
}

fn digest_of(algorithm: &str, bytes: &[u8]) -> String {
    match algorithm {
        "md5" => super::util::hex(&md5::Md5::digest(bytes)),
        "sha1" => super::util::hex(&sha1::Sha1::digest(bytes)),
        "sha256" => super::util::hex(&sha2::Sha256::digest(bytes)),
        _ => super::util::hex(&sha2::Sha512::digest(bytes)),
    }
}

/// `GET` of a repository path.
///
/// Errors: `NotFound`.
pub async fn get(ctx: &Ctx, actor: &Actor, owner: &str, path: &str) -> Result<Served, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Maven, owner);
    let resolved = reg.reader().await?;
    match parse_path(path).ok_or(Error::NotFound)? {
        Target::File {
            package,
            version,
            filename,
        } => Ok(Served::File(
            reg.download(&resolved, &package, &version, &filename, "").await?,
        )),
        Target::Checksum {
            package,
            version,
            filename,
            algorithm,
        } => {
            let ver = reg.version(&resolved, &package, &version).await?;
            let file = ver.file(&filename.to_lowercase(), "").ok_or(Error::NotFound)?;
            let value = match algorithm.as_str() {
                "md5" => file.md5.clone(),
                "sha1" => file.sha1.clone(),
                "sha256" => file.sha256.clone(),
                _ => file.sha512.clone(),
            };
            Ok(Served::Text(value.into_bytes(), "text/plain"))
        }
        Target::Metadata {
            package,
            version,
            algorithm,
        } => {
            let xml = match version {
                None => artifact_metadata(&reg, &resolved, &package).await?,
                Some(version) => snapshot_metadata(&reg, &resolved, &package, &version).await?,
            };
            Ok(match algorithm {
                None => Served::Text(xml.into_bytes(), "application/xml"),
                Some(alg) => Served::Text(digest_of(&alg, xml.as_bytes()).into_bytes(), "text/plain"),
            })
        }
    }
}

async fn artifact_metadata(
    reg: &Registry<'_>,
    owner: &crate::packages::Resolved,
    package: &str,
) -> Result<String, Error> {
    let vers = reg.versions(owner, Some(package)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    let (group, artifact) = package.split_once(':').unwrap_or((package, ""));
    let mut names: Vec<&str> = vers.iter().map(|v| v.version.as_str()).collect();
    names.sort_by(|a, b| compare_versions(a, b));
    let latest = names.last().copied().unwrap_or_default();
    let release = names.iter().rev().find(|v| !v.ends_with("-SNAPSHOT")).copied();
    let updated = vers.iter().map(|v| v.created_at).max().unwrap_or(reg.ctx.now());
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata>\n  <groupId>{}</groupId>\n  <artifactId>{}</artifactId>\n  <versioning>\n    <latest>{}</latest>\n",
        xml_escape(group),
        xml_escape(artifact),
        xml_escape(latest)
    );
    if let Some(release) = release {
        xml.push_str(&format!("    <release>{}</release>\n", xml_escape(release)));
    }
    xml.push_str("    <versions>\n");
    for v in &names {
        xml.push_str(&format!("      <version>{}</version>\n", xml_escape(v)));
    }
    xml.push_str(&format!(
        "    </versions>\n    <lastUpdated>{}</lastUpdated>\n  </versioning>\n</metadata>\n",
        compact(updated)
    ));
    Ok(xml)
}

/// `(timestamp, build, classifier, extension)` of a file `{artifact}-{base}-{ts}-{build}[-{classifier}].{ext}`.
fn snapshot_file(artifact: &str, base: &str, filename: &str) -> Option<(String, u64, String, String)> {
    let rest = filename.strip_prefix(&format!("{artifact}-{base}-"))?;
    let (stamp, rest) = rest.split_at_checked(15)?;
    if stamp.as_bytes().get(8) != Some(&b'.') {
        return None;
    }
    let rest = rest.strip_prefix('-')?;
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    let build: u64 = rest[..digits].parse().ok()?;
    let rest = &rest[digits..];
    let (classifier, extension) = match rest.strip_prefix('-') {
        Some(after) => {
            let (c, e) = after.split_once('.')?;
            (c.to_owned(), e.to_owned())
        }
        None => (String::new(), rest.strip_prefix('.')?.to_owned()),
    };
    Some((stamp.to_owned(), build, classifier, extension))
}

async fn snapshot_metadata(
    reg: &Registry<'_>,
    owner: &crate::packages::Resolved,
    package: &str,
    version: &str,
) -> Result<String, Error> {
    let ver = reg.version(owner, package, version).await?;
    let (group, artifact) = package.split_once(':').unwrap_or((package, ""));
    let base = version.strip_suffix("-SNAPSHOT").unwrap_or(version);
    let mut best: Vec<(String, u64, String, String)> = Vec::new();
    for file in &ver.files {
        if let Some(found) = snapshot_file(artifact, base, &file.name) {
            match best.iter_mut().find(|b| b.2 == found.2 && b.3 == found.3) {
                Some(slot) => {
                    if (&found.0, found.1) > (&slot.0, slot.1) {
                        *slot = found;
                    }
                }
                None => best.push(found),
            }
        }
    }
    let newest = best.iter().max_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata modelVersion=\"1.1.0\">\n  <groupId>{}</groupId>\n  <artifactId>{}</artifactId>\n  <version>{}</version>\n  <versioning>\n",
        xml_escape(group),
        xml_escape(artifact),
        xml_escape(version)
    );
    if let Some((stamp, build, ..)) = newest {
        xml.push_str(&format!(
            "    <snapshot>\n      <timestamp>{stamp}</timestamp>\n      <buildNumber>{build}</buildNumber>\n    </snapshot>\n"
        ));
    }
    xml.push_str(&format!(
        "    <lastUpdated>{}</lastUpdated>\n    <snapshotVersions>\n",
        compact(ver.created_at)
    ));
    for (stamp, build, classifier, extension) in &best {
        xml.push_str("      <snapshotVersion>\n");
        if !classifier.is_empty() {
            xml.push_str(&format!(
                "        <classifier>{}</classifier>\n",
                xml_escape(classifier)
            ));
        }
        xml.push_str(&format!(
            "        <extension>{}</extension>\n        <value>{base}-{stamp}-{build}</value>\n        <updated>{}</updated>\n      </snapshotVersion>\n",
            xml_escape(extension),
            stamp.replace('.', "")
        ));
    }
    xml.push_str("    </snapshotVersions>\n  </versioning>\n</metadata>\n");
    Ok(xml)
}

/// Deletes a version (`DELETE` of a path inside the version directory).
///
/// Errors: `NotFound`, `Forbidden`.
pub async fn delete(ctx: &Ctx, actor: &Actor, owner: &str, path: &str) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Maven, owner);
    let resolved = reg.writer().await?;
    match parse_path(path).ok_or(Error::NotFound)? {
        Target::File {
            package,
            version,
            filename,
        } => {
            reg.delete_file(&resolved, &package, &version, &filename, "")
                .await
        }
        _ => Err(Error::NotFound),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_read() {
        assert_eq!(
            parse_path("org/example/app/1.0/app-1.0.jar"),
            Some(Target::File {
                package: "org.example:app".into(),
                version: "1.0".into(),
                filename: "app-1.0.jar".into()
            })
        );
        assert_eq!(
            parse_path("org/example/app/1.0/app-1.0.jar.sha1"),
            Some(Target::Checksum {
                package: "org.example:app".into(),
                version: "1.0".into(),
                filename: "app-1.0.jar".into(),
                algorithm: "sha1".into()
            })
        );
        assert_eq!(
            parse_path("org/example/app/maven-metadata.xml"),
            Some(Target::Metadata {
                package: "org.example:app".into(),
                version: None,
                algorithm: None
            })
        );
        assert_eq!(
            parse_path("org/example/app/1.0-SNAPSHOT/maven-metadata.xml.md5"),
            Some(Target::Metadata {
                package: "org.example:app".into(),
                version: Some("1.0-SNAPSHOT".into()),
                algorithm: Some("md5".into())
            })
        );
        assert!(parse_path("org/../x/y/z").is_none());
        assert!(parse_path("a/b").is_none());
    }

    #[test]
    fn snapshot_files_are_taken_apart() {
        assert_eq!(
            snapshot_file("app", "1.0", "app-1.0-20200101.101010-3-sources.jar"),
            Some(("20200101.101010".into(), 3, "sources".into(), "jar".into()))
        );
        assert_eq!(
            snapshot_file("app", "1.0", "app-1.0-20200101.101010-12.pom"),
            Some(("20200101.101010".into(), 12, String::new(), "pom".into()))
        );
        assert!(snapshot_file("app", "1.0", "app-1.0.jar").is_none());
    }
}
