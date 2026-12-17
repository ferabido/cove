//! CRAN (E23.x, #332): an R package repository under `/api/packages/{owner}/cran`. Source packages are
//! uploaded with `PUT /src` (a `.tar.gz` made by `R CMD build`), binaries with
//! `PUT /bin?platform={windows|macosx}&rversion={x.y}` (a `.zip` or `.tgz` made by `R CMD INSTALL --build`).
//! The index `PACKAGES` (and `PACKAGES.gz`) is generated on request: `src/contrib/PACKAGES` and
//! `bin/{platform}/contrib/{rversion}/PACKAGES`, the layout `install.packages(repos = ...)` expects. The URL
//! layout follows Gitea's `routers/api/packages/cran` (MIT, see THIRD-PARTY-NOTICES.md); the code is our own.
//!
//! A package is the R package name, a version is its `Version`. The file is `{name}_{version}.tar.gz`
//! (source, composite key `src`), `.zip` (windows) or `.tgz` (macosx) with the key `{platform}|{rversion}`.
//! The index lists the newest version of every package that has a file in that directory. Binary directories
//! of macOS releases that carry the system name (`big-sur-arm64/...`) are not served.

use serde_json::{Value, json};

use super::debian::parse_control;
use super::util::{MAX_MEMBER, Zip, compare_versions, gzip, tar_gz_members};
use super::{Put, Registry, Ver, exists, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

/// Fields of `DESCRIPTION` copied into the `PACKAGES` index, in R's order.
const INDEX_FIELDS: [&str; 10] = [
    "Package",
    "Version",
    "Priority",
    "Depends",
    "Imports",
    "LinkingTo",
    "Suggests",
    "Enhances",
    "License",
    "NeedsCompilation",
];

/// Which directory of the repository.
#[derive(Clone, Copy, Debug)]
pub enum Kind<'a> {
    /// `src/contrib`.
    Source,
    /// `bin/{platform}/contrib/{rversion}`.
    Binary {
        /// `windows` or `macosx`.
        platform: &'a str,
        /// The R version of the directory, `4.3`.
        rversion: &'a str,
    },
}

impl Kind<'_> {
    fn key(&self) -> Result<String, Error> {
        match self {
            Kind::Source => Ok("src".to_owned()),
            Kind::Binary { platform, rversion } => {
                if !matches!(*platform, "windows" | "macosx") {
                    return Err(invalid("platform"));
                }
                let parts: Vec<&str> = rversion.split('.').collect();
                let numeric = parts
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
                if rversion.len() > 16 || parts.len() < 2 || !numeric {
                    return Err(invalid("rversion"));
                }
                Ok(format!("{platform}|{rversion}"))
            }
        }
    }

    fn extension(&self) -> &'static str {
        match self {
            Kind::Source => "tar.gz",
            Kind::Binary {
                platform: "windows", ..
            } => "zip",
            Kind::Binary { .. } => "tgz",
        }
    }
}

fn valid_name(name: &str) -> bool {
    name.len() >= 2
        && name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && !name.ends_with('.')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

/// R package versions: at least two numbers separated by `.` or `-`.
fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split(['.', '-']).collect();
    version.len() <= 64
        && parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// `(name, version)` of `{name}_{version}.{ext}`.
fn split_filename(filename: &str) -> Option<(&str, &str)> {
    let stem = filename
        .strip_suffix(".tar.gz")
        .or_else(|| filename.strip_suffix(".zip"))
        .or_else(|| filename.strip_suffix(".tgz"))?;
    stem.split_once('_')
}

fn description_of(kind: Kind<'_>, data: &[u8]) -> Option<Vec<(String, String)>> {
    let text = match kind {
        Kind::Binary {
            platform: "windows", ..
        } => {
            let zip = Zip::open(data)?;
            let entry = zip
                .entries
                .iter()
                .find(|e| e.name.split('/').count() == 2 && e.name.ends_with("/DESCRIPTION"))?;
            zip.read(entry, MAX_MEMBER)?
        }
        _ => {
            let members = tar_gz_members(
                data,
                |p| {
                    let p = p.trim_start_matches("./");
                    p.split('/').count() == 2 && p.ends_with("/DESCRIPTION")
                },
                MAX_MEMBER,
            )?;
            members.into_iter().next()?.1
        }
    };
    Some(parse_control(std::str::from_utf8(&text).ok()?))
}

fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Stores a source package (`PUT /src`) or a binary (`PUT /bin?platform=&rversion=`).
///
/// Errors: `Invalid` (`platform`, `rversion`, `package`, `name`, `version`), `Conflict` for a file that
/// exists.
pub async fn upload(ctx: &Ctx, actor: &Actor, owner: &str, kind: Kind<'_>, body: &[u8]) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cran, owner);
    let resolved = reg.writer().await?;
    let key = kind.key()?;
    let fields = description_of(kind, body).ok_or_else(|| invalid("package"))?;
    let name = field(&fields, "Package")
        .filter(|n| valid_name(n))
        .ok_or_else(|| invalid("name"))?;
    let version = field(&fields, "Version")
        .filter(|v| valid_version(v))
        .ok_or_else(|| invalid("version"))?;
    let filename = format!("{name}_{version}.{}", kind.extension());
    if let Ok(ver) = reg.version(&resolved, name, version).await
        && ver.file(&filename.to_lowercase(), &key).is_some()
    {
        return Err(exists());
    }
    let index: Vec<[&str; 2]> = INDEX_FIELDS
        .iter()
        .filter_map(|f| field(&fields, f).map(|v| [*f, v]))
        .collect();
    let metadata = json!({
        "title": field(&fields, "Title").unwrap_or(""),
        "description": field(&fields, "Description").unwrap_or(""),
        "url": field(&fields, "URL").unwrap_or(""),
        "license": field(&fields, "License").unwrap_or(""),
        "fields": index,
    });
    let staged = StagedBlob::from_bytes(ctx, body).await?;
    reg.put_staged(
        &resolved,
        Put {
            package: name,
            version,
            metadata: &metadata,
            filename: &filename,
            key: &key,
            content_type: "application/octet-stream",
            lead: matches!(kind, Kind::Source),
            existing: Existing::Conflict,
        },
        &staged,
    )
    .await?;
    Ok(())
}

fn paragraph(ver: &Ver, md5: &str) -> String {
    let mut out = String::new();
    let fields: Vec<(String, String)> = ver
        .metadata
        .get("fields")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|pair| {
                    Some((
                        pair.get(0)?.as_str()?.to_owned(),
                        pair.get(1)?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    for (key, value) in &fields {
        out.push_str(&format!("{key}: {value}\n"));
    }
    out.push_str(&format!("MD5sum: {md5}\n"));
    out
}

/// The `PACKAGES` index of a directory; the newest version of every package that has a file there.
///
/// Errors: `Invalid` for a platform or R version that is no directory, `NotFound` for an invisible owner.
pub async fn packages_index(ctx: &Ctx, actor: &Actor, owner: &str, kind: Kind<'_>) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cran, owner);
    let resolved = reg.reader().await?;
    let key = kind.key().map_err(|_| Error::NotFound)?;
    let mut newest: Vec<(&Ver, String)> = Vec::new();
    let vers = reg.versions(&resolved, None).await?;
    for ver in &vers {
        let Some(file) = ver.files.iter().find(|f| f.composite_key == key) else {
            continue;
        };
        match newest.iter_mut().find(|(v, _)| v.package == ver.package) {
            Some(slot) => {
                if compare_versions(&ver.version, &slot.0.version).is_gt() {
                    *slot = (ver, file.md5.clone());
                }
            }
            None => newest.push((ver, file.md5.clone())),
        }
    }
    newest.sort_by_key(|a| a.0.package.to_lowercase());
    Ok(newest
        .iter()
        .map(|(ver, md5)| paragraph(ver, md5))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// `PACKAGES.gz`.
pub async fn packages_index_gz(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    kind: Kind<'_>,
) -> Result<Vec<u8>, Error> {
    Ok(gzip(packages_index(ctx, actor, owner, kind).await?.as_bytes()))
}

/// Opens a package file.
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    kind: Kind<'_>,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cran, owner);
    let resolved = reg.reader().await?;
    let key = kind.key().map_err(|_| Error::NotFound)?;
    let (name, version) = split_filename(filename).ok_or(Error::NotFound)?;
    reg.download(&resolved, name, version, filename, &key).await
}

/// Deletes one package file (an addition to Gitea's protocol; the version goes with its last file).
///
/// Errors: `NotFound`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    kind: Kind<'_>,
    filename: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Cran, owner);
    let resolved = reg.writer().await?;
    let key = kind.key().map_err(|_| Error::NotFound)?;
    let (name, version) = split_filename(filename).ok_or(Error::NotFound)?;
    reg.delete_file(&resolved, name, version, filename, &key).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r_names_versions_and_files() {
        assert!(valid_name("data.table") && !valid_name("1abc") && !valid_name("a"));
        assert!(
            valid_version("1.0") && valid_version("0.9-3") && !valid_version("1") && !valid_version("1.a")
        );
        assert_eq!(split_filename("pkg.x_1.2-3.tar.gz"), Some(("pkg.x", "1.2-3")));
        assert!(
            Kind::Binary {
                platform: "linux",
                rversion: "4.3"
            }
            .key()
            .is_err()
        );
        assert_eq!(
            Kind::Binary {
                platform: "windows",
                rversion: "4.3"
            }
            .key()
            .unwrap(),
            "windows|4.3"
        );
    }
}
