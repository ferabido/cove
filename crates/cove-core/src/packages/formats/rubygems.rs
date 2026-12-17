//! RubyGems (E23.13): a gem server under `/api/packages/{owner}/rubygems` with Gitea's routes: `gem push` and
//! `gem yank`, the full index (`specs.4.8.gz`, `latest_specs.4.8.gz`, `prerelease_specs.4.8.gz`), the quick
//! gemspecs (`quick/Marshal.4.8/{gem}.gemspec.rz`) and the gem files (`gems/{gem}.gem`). `gem install` and
//! Bundler (which falls back to the full index when `/versions` answers 404) work against it.
//!
//! A package is the gem name, a version is the gem version and the file is `{name}-{version}[-{platform}].gem`
//! with the platform as composite key (empty for `ruby`). The metadata of a version is the gem specification
//! (`metadata.gz` of the `.gem`) as JSON, so the indexes and the quick gemspecs never open a file.
//!
//! The indexes are Ruby `Marshal` data (format 4.8): a small writer in this module writes the few object types they need.

use std::io::Write;

use serde_json::{Value, json};

use super::util::{MAX_MEMBER, compare_versions, decompress, tar_members, yaml_to_json};
use super::{Put, Registry, Ver, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::Existing;
use crate::packages::{FileDownload, PackageType};

/// A writer of Ruby's `Marshal` format 4.8 for the shapes of gem indexes and specifications.
mod marshal {
    /// The bytes and the symbol table of one dump.
    pub(super) struct Dump {
        pub(super) out: Vec<u8>,
        symbols: Vec<String>,
    }

    impl Dump {
        pub(super) fn new() -> Self {
            Self {
                out: vec![4, 8],
                symbols: Vec::new(),
            }
        }

        /// A fixnum-style integer as `Marshal` writes lengths and counts.
        pub(super) fn int_raw(&mut self, value: i64) {
            if value == 0 {
                self.out.push(0);
            } else if (1..123).contains(&value) {
                self.out.push(u8::try_from(value + 5).unwrap_or(0));
            } else if (-123..0).contains(&value) {
                self.out.push(u8::try_from((value - 5) & 0xff).unwrap_or(0));
            } else {
                let bytes = value.to_le_bytes();
                let mut len = 4;
                if value >= 0 {
                    while len > 1 && bytes[len - 1] == 0 {
                        len -= 1;
                    }
                    self.out.push(u8::try_from(len).unwrap_or(4));
                } else {
                    while len > 1 && bytes[len - 1] == 0xff {
                        len -= 1;
                    }
                    self.out.push(u8::try_from(256 - len).unwrap_or(0));
                }
                self.out.extend_from_slice(&bytes[..len]);
            }
        }

        pub(super) fn int(&mut self, value: i64) {
            self.out.push(b'i');
            self.int_raw(value);
        }

        pub(super) fn nil(&mut self) {
            self.out.push(b'0');
        }

        pub(super) fn boolean(&mut self, value: bool) {
            self.out.push(if value { b'T' } else { b'F' });
        }

        pub(super) fn symbol(&mut self, name: &str) {
            if let Some(index) = self.symbols.iter().position(|s| s == name) {
                self.out.push(b';');
                self.int_raw(index as i64);
            } else {
                self.symbols.push(name.to_owned());
                self.out.push(b':');
                self.int_raw(name.len() as i64);
                self.out.extend_from_slice(name.as_bytes());
            }
        }

        /// A string with its encoding: UTF-8 for text, US-ASCII for plain ASCII like Ruby does.
        pub(super) fn string(&mut self, text: &str) {
            self.out.push(b'I');
            self.out.push(b'"');
            self.int_raw(text.len() as i64);
            self.out.extend_from_slice(text.as_bytes());
            self.int_raw(1);
            self.symbol("E");
            self.boolean(true);
        }

        pub(super) fn array_head(&mut self, len: usize) {
            self.out.push(b'[');
            self.int_raw(len as i64);
        }

        pub(super) fn hash_head(&mut self, len: usize) {
            self.out.push(b'{');
            self.int_raw(len as i64);
        }

        /// The head of an object with `len` instance variables.
        pub(super) fn object_head(&mut self, class: &str, len: usize) {
            self.out.push(b'o');
            self.symbol(class);
            self.int_raw(len as i64);
        }

        /// The head of an object that dumps itself as one value (`marshal_dump`).
        pub(super) fn user_marshal_head(&mut self, class: &str) {
            self.out.push(b'U');
            self.symbol(class);
        }

        /// `Gem::Version`.
        pub(super) fn version(&mut self, version: &str) {
            self.user_marshal_head("Gem::Version");
            self.array_head(1);
            self.string(version);
        }

        /// `Gem::Requirement` from `(operator, version)` pairs.
        pub(super) fn requirement(&mut self, pairs: &[(String, String)]) {
            self.user_marshal_head("Gem::Requirement");
            self.array_head(1);
            self.array_head(pairs.len());
            for (op, version) in pairs {
                self.array_head(2);
                self.string(op);
                self.version(version);
            }
        }

        /// A `Time` at midnight UTC.
        pub(super) fn date(&mut self, year: i64, month: i64, day: i64) {
            let packed: u32 = (1 << 31)
                | (1 << 30)
                | (u32::try_from((year - 1900).clamp(0, 0xffff)).unwrap_or(0) << 14)
                | (u32::try_from((month - 1).clamp(0, 11)).unwrap_or(0) << 10)
                | (u32::try_from(day.clamp(1, 31)).unwrap_or(1) << 5);
            self.out.push(b'I');
            self.out.push(b'u');
            self.symbol("Time");
            self.int_raw(8);
            self.out.extend_from_slice(&packed.to_le_bytes());
            self.out.extend_from_slice(&0_u32.to_le_bytes());
            self.int_raw(1);
            self.symbol("zone");
            self.out.push(b'I');
            self.out.push(b'"');
            self.int_raw(3);
            self.out.extend_from_slice(b"UTC");
            self.int_raw(1);
            self.symbol("E");
            self.boolean(false);
        }

        /// A user-defined object (`_dump`): the class and the bytes.
        pub(super) fn user_defined(&mut self, class: &str, bytes: &[u8]) {
            self.out.push(b'u');
            self.symbol(class);
            self.int_raw(bytes.len() as i64);
            self.out.extend_from_slice(bytes);
        }
    }
}

/// `(operator, version)` pairs of a requirement list in the metadata.
type Requirement = Vec<(String, String)>;

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn version_ok(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 100
        && version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

fn platform_ok(platform: &str) -> bool {
    !platform.is_empty()
        && platform.len() <= 100
        && platform
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Whether a gem version is a pre-release (it has a letter).
fn is_prerelease(version: &str) -> bool {
    version.bytes().any(|b| b.is_ascii_alphabetic())
}

/// The file name of a gem.
pub fn gem_filename(name: &str, version: &str, platform: &str) -> String {
    if platform.is_empty() || platform == "ruby" {
        format!("{name}-{version}.gem")
    } else {
        format!("{name}-{version}-{platform}.gem")
    }
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// The requirement list of a parsed `Gem::Requirement`.
fn requirement(value: Option<&Value>) -> Requirement {
    let mut out = Vec::new();
    let list = value
        .and_then(|v| v.get("requirements"))
        .and_then(Value::as_array);
    for pair in list.into_iter().flatten() {
        let Some(pair) = pair.as_array() else { continue };
        let op = pair.first().and_then(Value::as_str);
        let version = pair.get(1).and_then(|v| v.get("version")).and_then(Value::as_str);
        if let (Some(op), Some(version)) = (op, version) {
            out.push((op.to_owned(), version.to_owned()));
        }
    }
    out
}

fn requirement_json(req: &Requirement) -> Value {
    Value::Array(req.iter().map(|(op, v)| json!([op, v])).collect())
}

fn requirement_from_json(value: Option<&Value>) -> Requirement {
    let mut out: Requirement = value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pair| {
            let pair = pair.as_array()?;
            Some((
                pair.first()?.as_str()?.to_owned(),
                pair.get(1)?.as_str()?.to_owned(),
            ))
        })
        .collect();
    if out.is_empty() {
        out.push((">=".into(), "0".into()));
    }
    out
}

/// The gem specification of a `.gem`: `(name, version, platform, metadata)`.
fn read_gem(data: &[u8]) -> Option<(String, String, String, Value)> {
    let members = tar_members(data, |p| p == "metadata.gz", MAX_MEMBER)?;
    let compressed = &members.first()?.1;
    let yaml = decompress("metadata.gz", compressed, usize::try_from(MAX_MEMBER).ok()?)?;
    let docs = yaml_rust2::YamlLoader::load_from_str(std::str::from_utf8(&yaml).ok()?).ok()?;
    let spec = yaml_to_json(docs.first()?, 0);
    let name = spec.get("name").and_then(Value::as_str)?.to_owned();
    let version = spec
        .get("version")
        .and_then(|v| v.get("version"))
        .and_then(Value::as_str)?
        .to_owned();
    let platform = spec
        .get("platform")
        .and_then(Value::as_str)
        .unwrap_or("ruby")
        .to_owned();
    let mut dependencies = Vec::new();
    for dep in spec
        .get("dependencies")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(dep_name) = dep.get("name").and_then(Value::as_str) else {
            continue;
        };
        let kind = dep
            .get("type")
            .and_then(Value::as_str)
            .map_or("runtime", |t| t.trim_start_matches(':'));
        dependencies.push(json!({
            "name": dep_name,
            "type": if kind == "development" { "development" } else { "runtime" },
            "requirements": requirement_json(&requirement(dep.get("requirement"))),
        }));
    }
    let meta = json!({
        "name": name,
        "version": version,
        "platform": platform,
        "summary": spec.get("summary").and_then(text),
        "description": spec.get("description").and_then(text),
        "authors": spec.get("authors").cloned().unwrap_or(Value::Null),
        "email": spec.get("email").cloned().unwrap_or(Value::Null),
        "homepage": spec.get("homepage").and_then(text),
        "licenses": spec.get("licenses").cloned().unwrap_or(Value::Null),
        "required_ruby_version": requirement_json(&requirement(spec.get("required_ruby_version"))),
        "required_rubygems_version": requirement_json(&requirement(spec.get("required_rubygems_version"))),
        "dependencies": dependencies,
        "metadata": spec.get("metadata").cloned().unwrap_or(Value::Null),
        "rubygems_version": spec.get("rubygems_version").and_then(text),
        "specification_version": spec.get("specification_version").and_then(text),
        "date": spec.get("date").and_then(text),
    });
    Some((name, version, platform, meta))
}

/// Stores a gem: the body of `POST /api/v1/gems`.
///
/// Errors: `Invalid` (`package`, `name`, `version`, `platform`), `Conflict` for a gem that exists.
pub async fn upload(ctx: &Ctx, actor: &Actor, owner: &str, body: &[u8]) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rubygems, owner);
    let resolved = reg.writer().await?;
    let (name, version, platform, meta) = read_gem(body).ok_or_else(|| invalid("package"))?;
    if !name_ok(&name) {
        return Err(invalid("name"));
    }
    if !version_ok(&version) {
        return Err(invalid("version"));
    }
    if !platform_ok(&platform) {
        return Err(invalid("platform"));
    }
    let key = if platform == "ruby" { "" } else { &platform };
    reg.put(
        &resolved,
        Put {
            package: &name,
            version: &version,
            metadata: &meta,
            filename: &gem_filename(&name, &version, &platform),
            key,
            content_type: "application/octet-stream",
            lead: true,
            existing: Existing::Conflict,
        },
        body,
    )
    .await?;
    Ok(())
}

/// Which index of the full index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Specs {
    /// `specs.4.8.gz`: every release.
    All,
    /// `latest_specs.4.8.gz`: the newest release of each gem and platform.
    Latest,
    /// `prerelease_specs.4.8.gz`: the pre-releases.
    Prerelease,
}

/// A file of a gem: the version with its platform.
struct Entry<'a> {
    ver: &'a Ver,
    platform: String,
}

fn entries(vers: &[Ver]) -> Vec<Entry<'_>> {
    let mut out: Vec<Entry<'_>> = vers
        .iter()
        .flat_map(|ver| {
            ver.files.iter().map(move |f| Entry {
                ver,
                platform: if f.composite_key.is_empty() {
                    "ruby".to_owned()
                } else {
                    f.composite_key.clone()
                },
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.ver
            .package
            .cmp(&b.ver.package)
            .then_with(|| compare_versions(&a.ver.version, &b.ver.version))
            .then_with(|| a.platform.cmp(&b.platform))
    });
    out
}

fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    super::util::gzip(data)
}

/// One of the three index files (gzip of the Marshal array of `[name, version, platform]`).
pub async fn specs(ctx: &Ctx, actor: &Actor, owner: &str, which: Specs) -> Result<Vec<u8>, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rubygems, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, None).await?;
    let all = entries(&vers);
    let chosen: Vec<&Entry<'_>> = match which {
        Specs::All => all.iter().filter(|e| !is_prerelease(&e.ver.version)).collect(),
        Specs::Prerelease => all.iter().filter(|e| is_prerelease(&e.ver.version)).collect(),
        Specs::Latest => {
            let mut latest: Vec<&Entry<'_>> = Vec::new();
            for entry in all.iter().filter(|e| !is_prerelease(&e.ver.version)) {
                // Entries are sorted by name and version: the last one of a name and platform wins.
                latest.retain(|l| !(l.ver.package == entry.ver.package && l.platform == entry.platform));
                latest.push(entry);
            }
            latest
        }
    };
    let mut dump = marshal::Dump::new();
    dump.array_head(chosen.len());
    for entry in chosen {
        dump.array_head(3);
        dump.string(&entry.ver.package);
        dump.version(&entry.ver.version);
        dump.string(&entry.platform);
    }
    Ok(gzip_bytes(&dump.out))
}

fn date_parts(meta: &Value, fallback: &str) -> (i64, i64, i64) {
    let text = meta.get("date").and_then(Value::as_str).unwrap_or(fallback);
    let mut parts = text.get(..10).unwrap_or("").split('-').map(str::parse::<i64>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(y)), Some(Ok(m)), Some(Ok(d))) => (y, m, d),
        _ => (1980, 1, 2),
    }
}

fn strings_or_nil(dump: &mut marshal::Dump, value: Option<&Value>) {
    match value {
        Some(Value::String(s)) => dump.string(s),
        Some(Value::Array(items)) => {
            let items: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            dump.array_head(items.len());
            for item in items {
                dump.string(item);
            }
        }
        _ => dump.nil(),
    }
}

fn spec_bytes(ver: &Ver, platform: &str) -> Vec<u8> {
    let meta = &ver.metadata;
    let mut dump = marshal::Dump::new();
    dump.array_head(19);
    dump.string(
        meta.get("rubygems_version")
            .and_then(Value::as_str)
            .unwrap_or("3.0.0"),
    );
    let spec_version = meta
        .get("specification_version")
        .and_then(Value::as_str)
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    dump.int(spec_version);
    dump.string(&ver.package);
    dump.version(&ver.version);
    let (year, month, day) = date_parts(meta, "1980-01-02");
    dump.date(year, month, day);
    dump.string(meta.get("summary").and_then(Value::as_str).unwrap_or(""));
    dump.requirement(&requirement_from_json(meta.get("required_ruby_version")));
    dump.requirement(&requirement_from_json(meta.get("required_rubygems_version")));
    dump.string(platform);
    let deps = meta
        .get("dependencies")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    dump.array_head(deps.len());
    for dep in &deps {
        let reqs = requirement_from_json(dep.get("requirements"));
        dump.object_head("Gem::Dependency", 5);
        dump.symbol("@name");
        dump.string(dep.get("name").and_then(Value::as_str).unwrap_or(""));
        dump.symbol("@requirement");
        dump.requirement(&reqs);
        dump.symbol("@type");
        dump.symbol(
            if dep.get("type").and_then(Value::as_str) == Some("development") {
                "development"
            } else {
                "runtime"
            },
        );
        dump.symbol("@prerelease");
        dump.boolean(false);
        dump.symbol("@version_requirements");
        dump.requirement(&reqs);
    }
    dump.string("");
    strings_or_nil(&mut dump, meta.get("email"));
    strings_or_nil(&mut dump, meta.get("authors"));
    match meta.get("description").and_then(Value::as_str) {
        Some(d) => dump.string(d),
        None => dump.nil(),
    }
    match meta.get("homepage").and_then(Value::as_str) {
        Some(h) => dump.string(h),
        None => dump.nil(),
    }
    dump.boolean(true);
    dump.string(platform);
    strings_or_nil(&mut dump, meta.get("licenses"));
    let metadata = meta.get("metadata").and_then(Value::as_object);
    dump.hash_head(metadata.map_or(0, serde_json::Map::len));
    for (key, value) in metadata.into_iter().flatten() {
        dump.string(key);
        dump.string(value.as_str().unwrap_or(""));
    }
    let mut outer = marshal::Dump::new();
    outer.user_defined("Gem::Specification", &dump.out);
    outer.out
}

fn find_gem<'a>(vers: &'a [Ver], filename: &str) -> Option<(&'a Ver, &'a cove_store::packages::FileRow)> {
    let lower = filename.to_lowercase();
    vers.iter()
        .find_map(|v| v.files.iter().find(|f| f.lower_name == lower).map(|f| (v, f)))
}

/// `quick/Marshal.4.8/{name}-{version}[-{platform}].gemspec.rz`: the zlib-compressed `Gem::Specification`.
///
/// Errors: `NotFound`.
pub async fn gemspec(ctx: &Ctx, actor: &Actor, owner: &str, filename: &str) -> Result<Vec<u8>, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rubygems, owner);
    let resolved = reg.reader().await?;
    let base = filename.strip_suffix(".gemspec.rz").ok_or(Error::NotFound)?;
    let vers = reg.versions(&resolved, None).await?;
    let (ver, file) = find_gem(&vers, &format!("{base}.gem")).ok_or(Error::NotFound)?;
    let platform = if file.composite_key.is_empty() {
        "ruby"
    } else {
        &file.composite_key
    };
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(&spec_bytes(ver, platform))
        .map_err(|_| Error::Internal)?;
    encoder.finish().map_err(|_| Error::Internal)
}

/// Opens `gems/{name}-{version}[-{platform}].gem`.
///
/// Errors: `NotFound`.
pub async fn download(ctx: &Ctx, actor: &Actor, owner: &str, filename: &str) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rubygems, owner);
    let resolved = reg.reader().await?;
    let vers = reg.versions(&resolved, None).await?;
    let (ver, file) = find_gem(&vers, filename).ok_or(Error::NotFound)?;
    reg.open_in(&resolved, ver, file).await
}

/// `gem yank`: deletes a gem (a version, and the platform when given).
///
/// Errors: `NotFound`.
pub async fn yank(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    name: &str,
    version: &str,
    platform: Option<&str>,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Rubygems, owner);
    let resolved = reg.writer().await?;
    let ver = reg.version(&resolved, name, version).await?;
    let wanted = platform.filter(|p| !p.is_empty() && *p != "ruby").unwrap_or("");
    let file = ver
        .files
        .iter()
        .find(|f| f.composite_key == wanted)
        .ok_or(Error::NotFound)?;
    reg.delete_file(
        &resolved,
        &ver.package,
        &ver.version,
        &file.name,
        &file.composite_key,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marshal_integers_follow_ruby() {
        let mut d = marshal::Dump::new();
        for v in [0, 1, 122, 123, 255, 256, 65535, 65536, -1, -123, -124, -256, -257] {
            d.int(v);
        }
        // Reference bytes of Ruby's Marshal.dump for the same numbers.
        let expected: &[u8] = &[
            4, 8, b'i', 0, b'i', 6, b'i', 127, b'i', 1, 123, b'i', 1, 255, b'i', 2, 0, 1, b'i', 2, 255, 255,
            b'i', 3, 0, 0, 1, b'i', 0xfa, b'i', 0x80, b'i', 0xff, 0x84, b'i', 0xff, 0x00, b'i', 0xfe, 0xff,
            0xfe,
        ];
        assert_eq!(d.out, expected);
    }

    #[test]
    fn version_and_strings_match_rubys_dump() {
        let mut d = marshal::Dump::new();
        d.array_head(1);
        d.array_head(3);
        d.string("hello");
        d.version("1.0.0");
        d.string("ruby");
        assert_eq!(
            d.out,
            b"\x04\x08[\x06[\x08I\"\nhello\x06:\x06ETU:\x11Gem::Version[\x06I\"\n1.0.0\x06;\x00TI\"\truby\x06;\x00T"
        );
    }

    #[test]
    fn prereleases_have_letters() {
        assert!(is_prerelease("1.0.0.pre1"));
        assert!(!is_prerelease("1.0.0"));
    }

    #[test]
    fn file_names_carry_the_platform() {
        assert_eq!(gem_filename("a", "1", "ruby"), "a-1.gem");
        assert_eq!(gem_filename("a", "1", "x86_64-linux"), "a-1-x86_64-linux.gem");
    }
}
