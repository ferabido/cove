//! RPM (E23.12): a yum/dnf repository under `/api/packages/{owner}/rpm[/{group}]`. A package is uploaded with
//! `PUT .../upload`; `repodata/repomd.xml` and the `primary`, `filelists` and `other` files are generated
//! from what the uploaded headers hold.
//!
//! The reader takes the lead, the signature header and the main header of the `.rpm` (big endian tag
//! tables); only the tags the repository metadata needs are read. A package is its name, a version is
//! `{version}-{release}`, the file is `{name}-{version}-{release}.{arch}.rpm` and the composite key is the
//! group (empty for the default one). The package metadata is the file property `rpm.meta`.
//!
//! The repository is not signed: the `.repo` file written for clients has `gpgcheck=0` (the library makes no
//! OpenPGP signatures; see `docs/dev/packages.md`).

use serde::{Deserialize, Serialize};

use super::util::{digests, gzip, xml_escape};
use super::{Put, Registry, Ver, invalid, registry_url};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::Existing;
use crate::packages::{FileDownload, PackageType};

const META: &str = "rpm.meta";

/// A dependency entry of a package.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct Dep {
    name: String,
    flags: u32,
    version: String,
}

/// What the repository metadata needs of a package.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Meta {
    name: String,
    epoch: u32,
    version: String,
    release: String,
    arch: String,
    summary: String,
    description: String,
    url: String,
    license: String,
    packager: String,
    group: String,
    buildhost: String,
    sourcerpm: String,
    buildtime: u64,
    installed: u64,
    archive: u64,
    header_start: usize,
    header_end: usize,
    provides: Vec<Dep>,
    requires: Vec<Dep>,
    conflicts: Vec<Dep>,
    obsoletes: Vec<Dep>,
    files: Vec<String>,
}

struct Header<'a> {
    /// `tag -> (type, count, offset)`.
    tags: std::collections::HashMap<u32, (u32, u32, usize)>,
    store: &'a [u8],
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// The header at `pos` and the position after it.
fn header_at(data: &[u8], pos: usize) -> Option<(Header<'_>, usize)> {
    if data.get(pos..pos + 4)? != [0x8e, 0xad, 0xe8, 0x01] {
        return None;
    }
    let count = usize::try_from(be32(data, pos + 8)?).ok()?;
    let size = usize::try_from(be32(data, pos + 12)?).ok()?;
    if count > 100_000 || size > 64 * 1024 * 1024 {
        return None;
    }
    let table = pos + 16;
    let store_start = table + count * 16;
    let store = data.get(store_start..store_start + size)?;
    let mut tags = std::collections::HashMap::new();
    for i in 0..count {
        let at = table + i * 16;
        let tag = be32(data, at)?;
        let kind = be32(data, at + 4)?;
        let offset = usize::try_from(be32(data, at + 8)?).ok()?;
        let n = be32(data, at + 12)?;
        tags.insert(tag, (kind, n, offset));
    }
    Some((Header { tags, store }, store_start + size))
}

impl Header<'_> {
    fn strings(&self, tag: u32) -> Vec<String> {
        let Some(&(kind, count, offset)) = self.tags.get(&tag) else {
            return Vec::new();
        };
        if !matches!(kind, 6 | 8 | 9) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut at = offset;
        for _ in 0..count.min(200_000) {
            let Some(rest) = self.store.get(at..) else { break };
            let Some(end) = rest.iter().position(|b| *b == 0) else {
                break;
            };
            out.push(String::from_utf8_lossy(&rest[..end]).into_owned());
            at += end + 1;
        }
        out
    }

    fn string(&self, tag: u32) -> String {
        self.strings(tag).into_iter().next().unwrap_or_default()
    }

    fn ints(&self, tag: u32) -> Vec<u64> {
        let Some(&(kind, count, offset)) = self.tags.get(&tag) else {
            return Vec::new();
        };
        let width = match kind {
            3 => 2,
            4 => 4,
            5 => 8,
            _ => return Vec::new(),
        };
        (0..count.min(200_000) as usize)
            .filter_map(|i| {
                let bytes = self.store.get(offset + i * width..offset + (i + 1) * width)?;
                Some(bytes.iter().fold(0_u64, |acc, b| (acc << 8) | u64::from(*b)))
            })
            .collect()
    }

    fn int(&self, tag: u32) -> u64 {
        self.ints(tag).first().copied().unwrap_or(0)
    }

    fn deps(&self, names: u32, flags: u32, versions: u32) -> Vec<Dep> {
        let names = self.strings(names);
        let flags = self.ints(flags);
        let versions = self.strings(versions);
        names
            .into_iter()
            .enumerate()
            .map(|(i, name)| Dep {
                name,
                flags: u32::try_from(flags.get(i).copied().unwrap_or(0)).unwrap_or(0),
                version: versions.get(i).cloned().unwrap_or_default(),
            })
            .collect()
    }
}

fn read_rpm(data: &[u8]) -> Option<Meta> {
    if data.get(..4)? != [0xed, 0xab, 0xee, 0xdb] {
        return None;
    }
    let (_, sig_end) = header_at(data, 96)?;
    let main = sig_end.next_multiple_of(8);
    let (h, end) = header_at(data, main)?;
    let mut files = Vec::new();
    let dirs = h.strings(1118);
    let bases = h.strings(1117);
    for (base, dir_index) in bases.iter().zip(h.ints(1116)) {
        files.push(format!("{}{base}", dirs.get(usize::try_from(dir_index).ok()?)?));
    }
    let installed = if h.int(5009) > 0 { h.int(5009) } else { h.int(1009) };
    Some(Meta {
        name: h.string(1000),
        epoch: u32::try_from(h.int(1003)).unwrap_or(0),
        version: h.string(1001),
        release: h.string(1002),
        arch: h.string(1022),
        summary: h.string(1004),
        description: h.string(1005),
        url: h.string(1020),
        license: h.string(1014),
        packager: h.string(1015),
        group: h.string(1016),
        buildhost: h.string(1007),
        sourcerpm: h.string(1044),
        buildtime: h.int(1006),
        installed,
        archive: h.int(1046),
        header_start: main,
        header_end: end,
        provides: h.deps(1047, 1112, 1113),
        requires: h
            .deps(1049, 1048, 1050)
            .into_iter()
            .filter(|d| !d.name.starts_with("rpmlib(") && d.flags & (1 << 24) == 0)
            .collect(),
        conflicts: h.deps(1054, 1053, 1055),
        obsoletes: h.deps(1090, 1114, 1115),
        files,
    })
}

fn token_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn plain_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

/// Whether a group name is usable (it must not be one of the fixed path words).
pub fn valid_group(group: &str) -> bool {
    token_ok(group) && !matches!(group, "upload" | "repodata" | "package") && !group.ends_with(".repo")
}

/// Stores an `.rpm` in a group (empty for the default group).
///
/// Errors: `Invalid` (`group`, `package`), `Conflict` for a file that exists.
pub async fn upload(ctx: &Ctx, actor: &Actor, owner: &str, group: &str, body: &[u8]) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rpm, owner);
    let resolved = reg.writer().await?;
    if !group.is_empty() && !valid_group(group) {
        return Err(invalid("group"));
    }
    let meta = read_rpm(body).ok_or_else(|| invalid("package"))?;
    if !plain_ok(&meta.name) || !plain_ok(&meta.version) || !plain_ok(&meta.release) || !token_ok(&meta.arch)
    {
        return Err(invalid("package"));
    }
    let version = format!("{}-{}", meta.version, meta.release);
    let filename = format!("{}-{version}.{}.rpm", meta.name, meta.arch);
    let metadata = serde_json::json!({"description": meta.summary, "epoch": meta.epoch});
    let added = reg
        .put(
            &resolved,
            Put {
                package: &meta.name,
                version: &version,
                metadata: &metadata,
                filename: &filename,
                key: group,
                content_type: "application/x-rpm",
                lead: true,
                existing: Existing::Conflict,
            },
            body,
        )
        .await?;
    reg.set_file_property(
        added.id,
        META,
        &serde_json::to_string(&meta).map_err(|_| Error::Internal)?,
    )
    .await
}

struct Item {
    meta: Meta,
    sha256: String,
    size: i64,
    created: i64,
}

async fn items(
    reg: &Registry<'_>,
    owner: &crate::packages::Resolved,
    group: &str,
) -> Result<Vec<Item>, Error> {
    let vers: Vec<Ver> = reg.versions(owner, None).await?;
    let mut out = Vec::new();
    for ver in &vers {
        for file in ver.files.iter().filter(|f| f.composite_key == group) {
            let Some(meta) = reg
                .file_property(file.id, META)
                .await?
                .and_then(|v| serde_json::from_str::<Meta>(&v).ok())
            else {
                continue;
            };
            out.push(Item {
                meta,
                sha256: file.sha256.clone(),
                size: file.size,
                created: file.created_at.as_unix_millis() / 1000,
            });
        }
    }
    out.sort_by(|a, b| {
        (&a.meta.name, &a.meta.version, &a.meta.release, &a.meta.arch).cmp(&(
            &b.meta.name,
            &b.meta.version,
            &b.meta.release,
            &b.meta.arch,
        ))
    });
    Ok(out)
}

fn flag_attr(flags: u32) -> Option<&'static str> {
    match flags & 0xf {
        2 => Some("LT"),
        4 => Some("GT"),
        8 => Some("EQ"),
        10 => Some("LE"),
        12 => Some("GE"),
        _ => None,
    }
}

fn entry(dep: &Dep) -> String {
    let mut out = format!("<rpm:entry name=\"{}\"", xml_escape(&dep.name));
    if let Some(flag) = flag_attr(dep.flags).filter(|_| !dep.version.is_empty()) {
        let (epoch, rest) = dep.version.split_once(':').unwrap_or(("0", &dep.version));
        let (ver, rel) = rest.split_once('-').map_or((rest, None), |(v, r)| (v, Some(r)));
        out.push_str(&format!(
            " flags=\"{flag}\" epoch=\"{}\" ver=\"{}\"",
            xml_escape(epoch),
            xml_escape(ver)
        ));
        if let Some(rel) = rel {
            out.push_str(&format!(" rel=\"{}\"", xml_escape(rel)));
        }
    }
    out.push_str("/>");
    out
}

fn version_tag(meta: &Meta) -> String {
    format!(
        "<version epoch=\"{}\" ver=\"{}\" rel=\"{}\"/>",
        meta.epoch,
        xml_escape(&meta.version),
        xml_escape(&meta.release)
    )
}

fn primary(items: &[Item]) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<metadata xmlns=\"http://linux.duke.edu/metadata/common\" xmlns:rpm=\"http://linux.duke.edu/metadata/rpm\" packages=\"{}\">\n",
        items.len()
    );
    for item in items {
        let m = &item.meta;
        out.push_str(&format!(
            "<package type=\"rpm\">\n<name>{}</name>\n<arch>{}</arch>\n{}\n<checksum type=\"sha256\" pkgid=\"YES\">{}</checksum>\n<summary>{}</summary>\n<description>{}</description>\n<packager>{}</packager>\n<url>{}</url>\n<time file=\"{}\" build=\"{}\"/>\n<size package=\"{}\" installed=\"{}\" archive=\"{}\"/>\n<location href=\"package/{}/{}-{}/{}\"/>\n<format>\n<rpm:license>{}</rpm:license>\n<rpm:vendor></rpm:vendor>\n<rpm:group>{}</rpm:group>\n<rpm:buildhost>{}</rpm:buildhost>\n<rpm:sourcerpm>{}</rpm:sourcerpm>\n<rpm:header-range start=\"{}\" end=\"{}\"/>\n",
            xml_escape(&m.name),
            xml_escape(&m.arch),
            version_tag(m),
            item.sha256,
            xml_escape(&m.summary),
            xml_escape(&m.description),
            xml_escape(&m.packager),
            xml_escape(&m.url),
            item.created,
            m.buildtime,
            item.size,
            m.installed,
            m.archive,
            super::util::encode_path(&m.name),
            super::util::encode_path(&m.version),
            super::util::encode_path(&m.release),
            super::util::encode_path(&m.arch),
            xml_escape(&m.license),
            xml_escape(&m.group),
            xml_escape(&m.buildhost),
            xml_escape(&m.sourcerpm),
            m.header_start,
            m.header_end,
        ));
        for (tag, deps) in [
            ("provides", &m.provides),
            ("requires", &m.requires),
            ("conflicts", &m.conflicts),
            ("obsoletes", &m.obsoletes),
        ] {
            if !deps.is_empty() {
                out.push_str(&format!("<rpm:{tag}>\n"));
                for dep in deps {
                    out.push_str(&entry(dep));
                    out.push('\n');
                }
                out.push_str(&format!("</rpm:{tag}>\n"));
            }
        }
        for file in m
            .files
            .iter()
            .filter(|f| f.contains("bin/") || f.starts_with("/etc/"))
        {
            out.push_str(&format!("<file>{}</file>\n", xml_escape(file)));
        }
        out.push_str("</format>\n</package>\n");
    }
    out.push_str("</metadata>\n");
    out
}

fn filelists(items: &[Item]) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<filelists xmlns=\"http://linux.duke.edu/metadata/filelists\" packages=\"{}\">\n",
        items.len()
    );
    for item in items {
        let m = &item.meta;
        out.push_str(&format!(
            "<package pkgid=\"{}\" name=\"{}\" arch=\"{}\">\n{}\n",
            item.sha256,
            xml_escape(&m.name),
            xml_escape(&m.arch),
            version_tag(m)
        ));
        for file in &m.files {
            out.push_str(&format!("<file>{}</file>\n", xml_escape(file)));
        }
        out.push_str("</package>\n");
    }
    out.push_str("</filelists>\n");
    out
}

fn other(items: &[Item]) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<otherdata xmlns=\"http://linux.duke.edu/metadata/other\" packages=\"{}\">\n",
        items.len()
    );
    for item in items {
        let m = &item.meta;
        out.push_str(&format!(
            "<package pkgid=\"{}\" name=\"{}\" arch=\"{}\">\n{}\n</package>\n",
            item.sha256,
            xml_escape(&m.name),
            xml_escape(&m.arch),
            version_tag(m)
        ));
    }
    out.push_str("</otherdata>\n");
    out
}

/// A generated metadata file: the type, the compressed bytes and the digests.
struct Generated {
    kind: &'static str,
    raw_sha256: String,
    raw_size: usize,
    gz: Vec<u8>,
    gz_sha256: String,
}

fn generate(items: &[Item]) -> Vec<Generated> {
    [
        ("primary", primary(items)),
        ("filelists", filelists(items)),
        ("other", other(items)),
    ]
    .into_iter()
    .map(|(kind, text)| {
        let gz = gzip(text.as_bytes());
        Generated {
            kind,
            raw_sha256: digests(text.as_bytes()).2,
            raw_size: text.len(),
            gz_sha256: digests(&gz).2,
            gz,
        }
    })
    .collect()
}

/// `repodata/repomd.xml`.
///
/// Errors: `NotFound` for a group without packages.
pub async fn repomd(ctx: &Ctx, actor: &Actor, owner: &str, group: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rpm, owner);
    let resolved = reg.reader().await?;
    let items = items(&reg, &resolved, group).await?;
    if items.is_empty() {
        return Err(Error::NotFound);
    }
    let revision = items.iter().map(|i| i.created).max().unwrap_or(0);
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<repomd xmlns=\"http://linux.duke.edu/metadata/repo\" xmlns:rpm=\"http://linux.duke.edu/metadata/rpm\">\n<revision>{revision}</revision>\n"
    );
    for g in generate(&items) {
        out.push_str(&format!(
            "<data type=\"{kind}\">\n<checksum type=\"sha256\">{gz}</checksum>\n<open-checksum type=\"sha256\">{raw}</open-checksum>\n<location href=\"repodata/{gz}-{kind}.xml.gz\"/>\n<timestamp>{revision}</timestamp>\n<size>{size}</size>\n<open-size>{open}</open-size>\n</data>\n",
            kind = g.kind,
            gz = g.gz_sha256,
            raw = g.raw_sha256,
            size = g.gz.len(),
            open = g.raw_size,
        ));
    }
    out.push_str("</repomd>\n");
    Ok(out)
}

/// `repodata/{sha256}-{type}.xml.gz`.
///
/// Errors: `NotFound` when the name is not the current file of a type.
pub async fn repodata_file(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    group: &str,
    filename: &str,
) -> Result<Vec<u8>, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rpm, owner);
    let resolved = reg.reader().await?;
    let items = items(&reg, &resolved, group).await?;
    generate(&items)
        .into_iter()
        .find(|g| *filename == format!("{}-{}.xml.gz", g.gz_sha256, g.kind))
        .map(|g| g.gz)
        .ok_or(Error::NotFound)
}

/// The `.repo` file for clients.
pub async fn repo_file(ctx: &Ctx, actor: &Actor, owner: &str, group: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rpm, owner);
    let resolved = reg.reader().await?;
    let base = registry_url(ctx, &resolved.row.name, "rpm");
    let (id, url) = if group.is_empty() {
        (resolved.row.name.clone(), base)
    } else {
        (
            format!("{}-{group}", resolved.row.name),
            format!("{base}/{group}"),
        )
    };
    Ok(format!(
        "[{id}]\nname={id}\nbaseurl={url}\nenabled=1\ngpgcheck=0\nrepo_gpgcheck=0\n"
    ))
}

/// Opens `package/{name}/{version}/{arch}`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    group: &str,
    name: &str,
    version: &str,
    arch: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rpm, owner);
    let resolved = reg.reader().await?;
    reg.download(
        &resolved,
        name,
        version,
        &format!("{name}-{version}.{arch}.rpm"),
        group,
    )
    .await
}

/// Deletes `package/{name}/{version}/{arch}`.
pub async fn delete(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    group: &str,
    name: &str,
    version: &str,
    arch: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rpm, owner);
    let resolved = reg.writer().await?;
    reg.delete_file(
        &resolved,
        name,
        version,
        &format!("{name}-{version}.{arch}.rpm"),
        group,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_flags_are_named() {
        assert_eq!(flag_attr(8), Some("EQ"));
        assert_eq!(flag_attr(12 | 64), Some("GE"));
        assert_eq!(flag_attr(0), None);
        assert!(!valid_group("upload"));
        assert!(!valid_group("x.repo"));
        assert!(valid_group("stable"));
    }

    #[test]
    fn entries_split_epoch_version_release() {
        let dep = Dep {
            name: "libc".into(),
            flags: 12,
            version: "1:2.3-4".into(),
        };
        assert_eq!(
            entry(&dep),
            "<rpm:entry name=\"libc\" flags=\"GE\" epoch=\"1\" ver=\"2.3\" rel=\"4\"/>"
        );
    }
}
