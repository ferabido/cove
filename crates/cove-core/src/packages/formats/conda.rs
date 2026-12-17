//! Conda (E23.x, #332): conda channels under `/api/packages/{owner}/conda[/{channel}]`. Packages are
//! uploaded as they are (`PUT .../{filename}`), `{subdir}/repodata.json` is generated on request and the
//! archives are served from `{subdir}/{filename}`. The URL layout follows Gitea's
//! `routers/api/packages/conda` (MIT, see THIRD-PARTY-NOTICES.md); the code is our own.
//!
//! A package is the conda name, a version is the conda version. Every build is a file named
//! `{name}-{version}-{build}.{conda|tar.bz2}` with the composite key `{channel}|{subdir}` (the channel is
//! empty for the owner's default channel). The `info/index.json` of the archive (and a few fields of
//! `info/about.json`) is read on upload and kept as the file property `conda.index`; the repodata entry of
//! a build is that index plus `md5`, `sha256` and `size`.
//!
//! Limits: `repodata.json.zst` and `.bz2`, `current_repodata.json` with pruned versions and `channeldata.json`
//! are not served (clients fall back to `repodata.json`); a repodata answer reads one property per build.

use std::collections::BTreeMap;
use std::io::Read;

use serde_json::{Map, Value, json};

use super::util::{MAX_MEMBER, Zip, tar_members};
use super::{Put, Registry, exists, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

const INDEX: &str = "conda.index";

fn token_ok(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'+' | b'!'))
}

/// Whether `name` is a channel or subdirectory name.
pub fn valid_segment(name: &str) -> bool {
    token_ok(name, 64) && !is_archive_name(name)
}

/// Whether a name is an archive file name (`.conda` or `.tar.bz2`).
pub fn is_archive_name(name: &str) -> bool {
    name.ends_with(".conda") || name.ends_with(".tar.bz2")
}

/// `(name, version, build, extension)` of `name-version-build.ext`.
fn split_filename(filename: &str) -> Option<(&str, &str, &str, &'static str)> {
    let (stem, ext) = if let Some(stem) = filename.strip_suffix(".tar.bz2") {
        (stem, ".tar.bz2")
    } else {
        (filename.strip_suffix(".conda")?, ".conda")
    };
    let (rest, build) = stem.rsplit_once('-')?;
    let (name, version) = rest.rsplit_once('-')?;
    (!name.is_empty() && !version.is_empty() && !build.is_empty()).then_some((name, version, build, ext))
}

fn key(channel: &str, subdir: &str) -> String {
    format!("{channel}|{subdir}")
}

struct Index {
    index: Map<String, Value>,
    about: Map<String, Value>,
}

fn read_members<R: Read>(archive: R) -> Option<Index> {
    let members = tar_members(
        archive,
        |p| matches!(p.trim_start_matches("./"), "info/index.json" | "info/about.json"),
        MAX_MEMBER,
    )?;
    let object = |name: &str| -> Option<Map<String, Value>> {
        let (_, bytes) = members.iter().find(|(p, _)| p.trim_start_matches("./") == name)?;
        match serde_json::from_slice(bytes).ok()? {
            Value::Object(map) => Some(map),
            _ => None,
        }
    };
    Some(Index {
        index: object("info/index.json")?,
        about: object("info/about.json").unwrap_or_default(),
    })
}

fn read_package(filename: &str, data: &[u8]) -> Option<Index> {
    if filename.ends_with(".tar.bz2") {
        return read_members(bzip2_rs::DecoderReader::new(data));
    }
    let zip = Zip::open(data)?;
    let entry = zip
        .entries
        .iter()
        .find(|e| e.name.starts_with("info-") && e.name.ends_with(".tar.zst"))?;
    // The info archive is small; the compressed member is read whole, the tar is streamed.
    let compressed = zip.read(entry, 256 * 1024 * 1024)?;
    read_members(zstd::stream::read::Decoder::new(compressed.as_slice()).ok()?)
}

/// Stores a package: the body of `PUT /{channel}/{filename}`; `channel` is empty for the default channel.
///
/// Errors: `Invalid` (`channel`, `filename`, `package`, `name`, `version`, `build`), `Conflict` for a build
/// that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    channel: &str,
    filename: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conda, owner);
    let resolved = reg.writer().await?;
    if !channel.is_empty() && !valid_segment(channel) {
        return Err(invalid("channel"));
    }
    let (name, version, build, _) = split_filename(filename).ok_or_else(|| invalid("filename"))?;
    if !token_ok(name, 128) || !token_ok(version, 128) || !token_ok(build, 128) {
        return Err(invalid("filename"));
    }
    let parsed = read_package(filename, body).ok_or_else(|| invalid("package"))?;
    let text = |field: &str| parsed.index.get(field).and_then(Value::as_str).unwrap_or("");
    if !text("name").eq_ignore_ascii_case(name) {
        return Err(invalid("name"));
    }
    if text("version") != version {
        return Err(invalid("version"));
    }
    if text("build") != build {
        return Err(invalid("build"));
    }
    let subdir = match text("subdir") {
        "" => "noarch".to_owned(),
        other if valid_segment(other) => other.to_owned(),
        _ => return Err(invalid("subdir")),
    };
    let key = key(channel, &subdir);
    // The same file name in the same channel and subdirectory is one build.
    if let Ok(ver) = reg.version(&resolved, name, version).await
        && ver.file(&filename.to_lowercase(), &key).is_some()
    {
        return Err(exists());
    }
    let license = text("license").to_owned();
    let mut index = parsed.index.clone();
    index.insert("subdir".into(), json!(subdir));
    let mut about = Map::new();
    for field in ["description", "summary", "home", "dev_url", "doc_url"] {
        if let Some(value) = parsed.about.get(field).and_then(Value::as_str) {
            about.insert(
                field.to_owned(),
                json!(value.chars().take(2000).collect::<String>()),
            );
        }
    }
    let metadata = json!({"name": name, "about": about, "license": license});
    let staged = StagedBlob::from_bytes(ctx, body).await?;
    let file = reg
        .put_staged(
            &resolved,
            Put {
                package: name,
                version,
                metadata: &metadata,
                filename,
                key: &key,
                content_type: "application/octet-stream",
                lead: true,
                existing: Existing::Conflict,
            },
            &staged,
        )
        .await?;
    reg.set_file_property(file.id, INDEX, &Value::Object(index).to_string())
        .await
}

/// `{subdir}/repodata.json` of a channel.
///
/// Errors: `Invalid` (`channel`, `subdir`), `NotFound` for an owner that is not visible.
pub async fn repodata(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    channel: &str,
    subdir: &str,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conda, owner);
    let resolved = reg.reader().await?;
    if (!channel.is_empty() && !valid_segment(channel)) || !valid_segment(subdir) {
        return Err(Error::NotFound);
    }
    let wanted = key(channel, subdir);
    let mut tarballs: BTreeMap<String, Value> = BTreeMap::new();
    let mut conda: BTreeMap<String, Value> = BTreeMap::new();
    for ver in reg.versions(&resolved, None).await? {
        for file in ver.files.iter().filter(|f| f.composite_key == wanted) {
            let mut entry = match reg.file_property(file.id, INDEX).await? {
                Some(text) => match serde_json::from_str::<Value>(&text) {
                    Ok(Value::Object(map)) => map,
                    _ => Map::new(),
                },
                None => Map::new(),
            };
            entry.insert("md5".into(), json!(file.md5));
            entry.insert("sha256".into(), json!(file.sha256));
            entry.insert("size".into(), json!(file.size));
            let target = if file.name.ends_with(".conda") {
                &mut conda
            } else {
                &mut tarballs
            };
            target.insert(file.name.clone(), Value::Object(entry));
        }
    }
    Ok(json!({
        "info": {"subdir": subdir},
        "packages": tarballs,
        "packages.conda": conda,
        "removed": [],
        "repodata_version": 1,
    }))
}

fn locate(filename: &str) -> Result<(&str, &str), Error> {
    split_filename(filename)
        .map(|(name, version, _, _)| (name, version))
        .ok_or(Error::NotFound)
}

/// Opens a package archive.
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    channel: &str,
    subdir: &str,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conda, owner);
    let resolved = reg.reader().await?;
    let (name, version) = locate(filename)?;
    reg.download(&resolved, name, version, filename, &key(channel, subdir))
        .await
}

/// Deletes one build (an addition to Gitea's protocol; the version goes with its last build).
///
/// Errors: `NotFound`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    channel: &str,
    subdir: &str,
    filename: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conda, owner);
    let resolved = reg.writer().await?;
    let (name, version) = locate(filename)?;
    reg.delete_file(&resolved, name, version, filename, &key(channel, subdir))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_split_from_the_right() {
        assert_eq!(
            split_filename("numpy-base-1.26.4-py311h_0.tar.bz2"),
            Some(("numpy-base", "1.26.4", "py311h_0", ".tar.bz2"))
        );
        assert_eq!(split_filename("a-1.0-0.conda"), Some(("a", "1.0", "0", ".conda")));
        assert_eq!(split_filename("a-1.0.conda"), None);
        assert_eq!(split_filename("a-1.0-0.zip"), None);
        assert!(valid_segment("linux-64") && !valid_segment("x.conda") && !valid_segment("a/b"));
    }
}
