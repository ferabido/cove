//! Debian (E23.12): an apt repository under `/api/packages/{owner}/debian`. Packages are uploaded per
//! distribution and component (`PUT /pool/{distribution}/{component}/upload`); `dists/{distribution}/Release`
//! and the `Packages` indexes are generated on request.
//!
//! The control fields of the package come from `control.tar.{gz,xz,zst}` of the `.deb` (an `ar` archive). A
//! package is its name, a version is the Debian version, a file is `{name}_{version}_{arch}.deb` (the epoch
//! is left out of the file name) with the composite key `{distribution}|{component}`; the control fields are
//! the file property `debian.control`.
//!
//! The server does not sign `Release`: `InRelease`, `Release.gpg` and `repository.key` answer 404, so clients
//! use `[trusted=yes]` (or `[allow-insecure=yes]`). Signing needs an OpenPGP signature the library does not
//! make (see `docs/dev/packages.md`).

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::util::{MAX_MEMBER, decompress, digests, gzip, rfc2822, tar_members};
use super::{Put, Registry, Ver, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::Existing;
use crate::packages::{FileDownload, PackageType};

const CONTROL: &str = "debian.control";

fn token_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_name(name: &str) -> bool {
    name.len() >= 2
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-'))
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'~' | b':' | b'-'))
}

fn valid_arch(arch: &str) -> bool {
    !arch.is_empty()
        && arch.len() <= 32
        && arch
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The members of an `ar` archive.
fn ar_members(data: &[u8]) -> Option<Vec<(String, &[u8])>> {
    let mut rest = data.strip_prefix(b"!<arch>\n")?;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let head = rest.get(..60)?;
        if &head[58..60] != b"`\n" {
            return None;
        }
        let name = String::from_utf8_lossy(&head[..16])
            .trim()
            .trim_end_matches('/')
            .to_owned();
        let size: usize = String::from_utf8_lossy(&head[48..58]).trim().parse().ok()?;
        let body = rest.get(60..60 + size)?;
        out.push((name, body));
        let next = 60 + size + (size % 2);
        rest = rest.get(next..).unwrap_or(&[]);
        if out.len() > 16 {
            return None;
        }
    }
    Some(out)
}

/// Parses `Key: value` paragraphs of a control file (the first paragraph); continuation lines stay with the
/// field, each on its own line starting with a space.
pub(crate) fn parse_control(text: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            if fields.is_empty() {
                continue;
            }
            break;
        }
        if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = fields.last_mut() {
                value.push('\n');
                value.push_str(line);
            }
        } else if let Some((key, value)) = line.split_once(':') {
            fields.push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
    fields
}

fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn control_of(deb: &[u8]) -> Option<Vec<(String, String)>> {
    let members = ar_members(deb)?;
    let (name, data) = members.iter().find(|(n, _)| n.starts_with("control.tar"))?;
    let tar = decompress(name, data, 16 * 1024 * 1024)?;
    let files = tar_members(&tar[..], |p| p.trim_start_matches("./") == "control", MAX_MEMBER)?;
    let text = String::from_utf8(files.into_iter().next()?.1).ok()?;
    Some(parse_control(&text))
}

fn strip_epoch(version: &str) -> &str {
    version.split_once(':').map_or(version, |(_, v)| v)
}

fn file_name(name: &str, version: &str, arch: &str) -> String {
    format!("{name}_{}_{arch}.deb", strip_epoch(version))
}

/// Stores a `.deb` for a distribution and component.
///
/// Errors: `Invalid` (`distribution`, `component`, `package`: not a Debian package or without the
/// mandatory control fields), `Conflict` for a file that exists.
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    distribution: &str,
    component: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Debian, owner);
    let resolved = reg.writer().await?;
    if !token_ok(distribution) {
        return Err(invalid("distribution"));
    }
    if !token_ok(component) {
        return Err(invalid("component"));
    }
    let control = control_of(body).ok_or_else(|| invalid("package"))?;
    let name = field(&control, "Package")
        .filter(|n| valid_name(n))
        .ok_or_else(|| invalid("package"))?;
    let version = field(&control, "Version")
        .filter(|v| valid_version(v))
        .ok_or_else(|| invalid("version"))?;
    let arch = field(&control, "Architecture")
        .filter(|a| valid_arch(a))
        .ok_or_else(|| invalid("architecture"))?;
    let description = field(&control, "Description")
        .and_then(|d| d.lines().next())
        .unwrap_or("");
    let key = format!("{distribution}|{component}");
    let metadata = json!({"description": description});
    let filename = file_name(name, version, arch);
    let added = reg
        .put(
            &resolved,
            Put {
                package: name,
                version,
                metadata: &metadata,
                filename: &filename,
                key: &key,
                content_type: "application/vnd.debian.binary-package",
                lead: true,
                existing: Existing::Conflict,
            },
            body,
        )
        .await?;
    let encoded: Vec<Value> = control.iter().map(|(k, v)| json!([k, v])).collect();
    reg.set_file_property(added.id, CONTROL, &Value::Array(encoded).to_string())
        .await
}

/// One file of the repository with its control fields.
struct Entry {
    distribution: String,
    component: String,
    arch: String,
    name: String,
    version: String,
    file: cove_store::packages::FileRow,
    control: Vec<(String, String)>,
}

async fn entries(reg: &Registry<'_>, owner: &crate::packages::Resolved) -> Result<Vec<Entry>, Error> {
    let vers: Vec<Ver> = reg.versions(owner, None).await?;
    let mut out = Vec::new();
    for ver in vers {
        for file in &ver.files {
            let Some((distribution, component)) = file.composite_key.split_once('|') else {
                continue;
            };
            let control: Vec<(String, String)> = reg
                .file_property(file.id, CONTROL)
                .await?
                .and_then(|v| serde_json::from_str::<Vec<(String, String)>>(&v).ok())
                .unwrap_or_default();
            let arch = field(&control, "Architecture").unwrap_or("all").to_owned();
            out.push(Entry {
                distribution: distribution.to_owned(),
                component: component.to_owned(),
                arch,
                name: ver.package.clone(),
                version: ver.version.clone(),
                file: file.clone(),
                control,
            });
        }
    }
    out.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| super::util::compare_versions(&b.version, &a.version))
    });
    Ok(out)
}

fn stanza(entry: &Entry) -> String {
    let mut out = String::new();
    for (key, value) in &entry.control {
        if matches!(
            key.to_ascii_lowercase().as_str(),
            "filename" | "size" | "md5sum" | "sha1" | "sha256" | "sha512"
        ) {
            continue;
        }
        out.push_str(&format!("{key}: {value}\n"));
    }
    out.push_str(&format!(
        "Filename: pool/{}/{}/{}\nSize: {}\nMD5sum: {}\nSHA1: {}\nSHA256: {}\nSHA512: {}\n\n",
        entry.distribution,
        entry.component,
        entry.file.name,
        entry.file.size,
        entry.file.md5,
        entry.file.sha1,
        entry.file.sha256,
        entry.file.sha512
    ));
    out
}

fn packages_text(all: &[Entry], distribution: &str, component: &str, arch: &str) -> String {
    all.iter()
        .filter(|e| {
            e.distribution == distribution && e.component == component && (e.arch == arch || e.arch == "all")
        })
        .map(stanza)
        .collect()
}

/// `dists/{distribution}/Release`.
///
/// Errors: `NotFound` for a distribution without packages.
pub async fn release(ctx: &Ctx, actor: &Actor, owner: &str, distribution: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Debian, owner);
    let resolved = reg.reader().await?;
    let all: Vec<Entry> = entries(&reg, &resolved)
        .await?
        .into_iter()
        .filter(|e| e.distribution == distribution)
        .collect();
    if all.is_empty() {
        return Err(Error::NotFound);
    }
    let components: BTreeSet<&str> = all.iter().map(|e| e.component.as_str()).collect();
    let mut archs: BTreeSet<&str> = all
        .iter()
        .map(|e| e.arch.as_str())
        .filter(|a| *a != "all")
        .collect();
    if archs.is_empty() {
        archs.insert("amd64");
    }
    let (mut md5, mut sha1, mut sha256) = (String::new(), String::new(), String::new());
    for component in &components {
        for arch in &archs {
            let plain = packages_text(&all, distribution, component, arch).into_bytes();
            let gz = gzip(&plain);
            for (suffix, data) in [("", &plain), (".gz", &gz)] {
                let (m, s1, s256) = digests(data);
                let path = format!("{component}/binary-{arch}/Packages{suffix}");
                md5.push_str(&format!(" {m} {:>16} {path}\n", data.len()));
                sha1.push_str(&format!(" {s1} {:>16} {path}\n", data.len()));
                sha256.push_str(&format!(" {s256} {:>16} {path}\n", data.len()));
            }
        }
    }
    let list = |set: &BTreeSet<&str>| set.iter().copied().collect::<Vec<_>>().join(" ");
    Ok(format!(
        "Origin: {owner}\nLabel: {owner}\nSuite: {distribution}\nCodename: {distribution}\nDate: {}\nArchitectures: {}\nComponents: {}\nDescription: Debian packages of {owner}\nMD5Sum:\n{md5}SHA1:\n{sha1}SHA256:\n{sha256}",
        rfc2822(ctx.now()),
        list(&archs),
        list(&components)
    ))
}

/// `dists/{distribution}/{component}/binary-{arch}/Packages` (gzip-compressed with `gz`).
pub async fn packages(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    distribution: &str,
    component: &str,
    arch: &str,
    gz: bool,
) -> Result<Vec<u8>, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Debian, owner);
    let resolved = reg.reader().await?;
    let all = entries(&reg, &resolved).await?;
    if !all
        .iter()
        .any(|e| e.distribution == distribution && e.component == component)
    {
        return Err(Error::NotFound);
    }
    let text = packages_text(&all, distribution, component, arch).into_bytes();
    Ok(if gz { gzip(&text) } else { text })
}

/// Opens `pool/{distribution}/{component}/{file}`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    distribution: &str,
    component: &str,
    filename: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Debian, owner);
    let resolved = reg.reader().await?;
    let key = format!("{distribution}|{component}");
    let name = filename.split('_').next().unwrap_or("");
    let vers = reg.versions(&resolved, Some(name)).await?;
    let ver = vers
        .iter()
        .find(|v| v.file(&filename.to_lowercase(), &key).is_some())
        .ok_or(Error::NotFound)?;
    reg.download(&resolved, &ver.package, &ver.version, filename, &key)
        .await
}

/// Deletes the file of a package for a distribution, component and architecture.
#[allow(clippy::too_many_arguments)]
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    distribution: &str,
    component: &str,
    name: &str,
    version: &str,
    arch: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Debian, owner);
    let resolved = reg.writer().await?;
    let key = format!("{distribution}|{component}");
    reg.delete_file(&resolved, name, version, &file_name(name, version, arch), &key)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_files_are_parsed() {
        let c = parse_control(
            "Package: hello\nVersion: 1:2.0-1\nDescription: Say hello\n and more\n text\n\nPackage: other\n",
        );
        assert_eq!(field(&c, "package"), Some("hello"));
        assert_eq!(field(&c, "Description"), Some("Say hello\n and more\n text"));
        assert_eq!(c.len(), 3);
        assert_eq!(file_name("hello", "1:2.0-1", "amd64"), "hello_2.0-1_amd64.deb");
    }

    #[test]
    fn ar_archives_are_split() {
        let mut ar = b"!<arch>\n".to_vec();
        for (name, data) in [("debian-binary", b"2.0\n".as_slice()), ("control.tar.gz", b"abc")] {
            ar.extend_from_slice(
                format!(
                    "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
                    0,
                    0,
                    0,
                    "100644",
                    data.len()
                )
                .as_bytes(),
            );
            ar.extend_from_slice(data);
            if data.len() % 2 == 1 {
                ar.push(b'\n');
            }
        }
        let members = ar_members(&ar).unwrap();
        assert_eq!(members.len(), 2);
        assert_eq!(members[1].0, "control.tar.gz");
        assert_eq!(members[1].1, b"abc");
    }
}
