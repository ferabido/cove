//! Conan 2 (E23.x, #332): a Conan remote under `/api/packages/{owner}/conan`. The routes are the ones the
//! Conan 2 client calls (`/v1/ping`, `/v2/users/authenticate`, `/v2/conans/...`); the URL layout follows
//! Gitea's `routers/api/packages/conan` (MIT, see THIRD-PARTY-NOTICES.md), the code is our own.
//!
//! A package is the recipe name. A version is the recipe version, plus `@{user}@{channel}` when the
//! reference has a user and a channel (`_` in URLs means none). Every file of the remote is a file of the
//! version: its name is the path below the revision (`conanfile.py`, `conanmanifest.txt`,
//! `conan_package.tgz`, `metadata/sign`, ...) and the composite key holds the revision: `{rrev}` for a file
//! of a recipe revision, `{rrev}:{package_id}:{prev}` for a file of a package revision. The time of a
//! revision is the time of its first file; the latest revision is the newest one. The `conaninfo.txt` of a
//! package revision is parsed on upload and kept as the file property `conan.info` for package searches.
//!
//! Only the v2 API with revisions is served (Conan 2 clients); the Conan 1 `v1` routes (except `ping`)
//! are not.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::util::rfc3339_millis;
use super::{Put, Registry, Ver, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::git_auth::GitCredentials;
use crate::packages::blobs::Existing;
use crate::packages::cleanup::glob_match;
use crate::packages::{FileDownload, PackageType, issue_registry_token};

const INFO: &str = "conan.info";

/// The capabilities `GET /v1/ping` announces (`X-Conan-Server-Capabilities`).
pub const CAPABILITIES: &str = "revisions";

/// A recipe reference without revision: `name/version@user/channel`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The recipe name.
    pub name: String,
    /// The recipe version.
    pub version: String,
    /// The user, empty for none (`_` in URLs).
    pub user: String,
    /// The channel, empty for none.
    pub channel: String,
}

fn token_ok(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'.' | b'-'))
}

impl Reference {
    /// Reads the four URL segments (`_` for no user or channel).
    ///
    /// Errors: `Invalid` (`name`, `version`, `user`, `channel`).
    pub fn parse(name: &str, version: &str, user: &str, channel: &str) -> Result<Self, Error> {
        if !token_ok(name, 100) {
            return Err(invalid("name"));
        }
        if !token_ok(version, 200) {
            return Err(invalid("version"));
        }
        let none = |s: &str| s == "_";
        let user_ok = none(user) || token_ok(user, 100);
        let channel_ok = none(channel) || token_ok(channel, 100);
        if !user_ok {
            return Err(invalid("user"));
        }
        if !channel_ok {
            return Err(invalid("channel"));
        }
        // User and channel come together, as in Conan.
        if none(user) != none(channel) {
            return Err(invalid("channel"));
        }
        Ok(Self {
            name: name.to_owned(),
            version: version.to_owned(),
            user: if none(user) {
                String::new()
            } else {
                user.to_owned()
            },
            channel: if none(channel) {
                String::new()
            } else {
                channel.to_owned()
            },
        })
    }

    /// The version string the registry stores.
    fn stored_version(&self) -> String {
        if self.user.is_empty() {
            self.version.clone()
        } else {
            format!("{}@{}@{}", self.version, self.user, self.channel)
        }
    }

    /// `name/version` or `name/version@user/channel`.
    fn text(&self) -> String {
        if self.user.is_empty() {
            format!("{}/{}", self.name, self.version)
        } else {
            format!("{}/{}@{}/{}", self.name, self.version, self.user, self.channel)
        }
    }

    fn metadata(&self) -> Value {
        json!({"name": self.name, "version": self.version, "user": self.user, "channel": self.channel})
    }
}

fn revision_ok(text: &str) -> bool {
    !text.is_empty() && text.len() <= 64 && text.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn package_id_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn path_ok(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 255
        && path.split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'.' | b'-' | b'@'))
        })
}

/// A package binary: its id and revision.
#[derive(Clone, Copy, Debug)]
pub struct PackageRef<'a> {
    /// The package id.
    pub id: &'a str,
    /// The package revision.
    pub revision: &'a str,
}

/// A revision and its time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// The revision.
    pub revision: String,
    /// The time of its first file, `2026-12-17T10:20:30.123Z`.
    pub time: String,
}

fn recipe_key(rrev: &str) -> Result<String, Error> {
    revision_ok(rrev)
        .then(|| rrev.to_owned())
        .ok_or_else(|| invalid("revision"))
}

fn package_key(rrev: &str, package: PackageRef<'_>) -> Result<String, Error> {
    if !revision_ok(rrev) || !revision_ok(package.revision) {
        return Err(invalid("revision"));
    }
    if !package_id_ok(package.id) {
        return Err(invalid("package_id"));
    }
    Ok(format!("{rrev}:{}:{}", package.id, package.revision))
}

/// A file key split into its parts.
enum Key<'a> {
    Recipe(&'a str),
    Package {
        rrev: &'a str,
        id: &'a str,
        prev: &'a str,
    },
}

fn split_key(key: &str) -> Option<Key<'_>> {
    let mut parts = key.split(':');
    match (parts.next()?, parts.next(), parts.next(), parts.next()) {
        (rrev, None, _, _) => Some(Key::Recipe(rrev)),
        (rrev, Some(id), Some(prev), None) => Some(Key::Package { rrev, id, prev }),
        _ => None,
    }
}

/// Revisions with their first-file time, newest first: `(revision, millis, id)`.
fn newest_first(mut found: Vec<(String, i64, i64)>) -> Vec<Revision> {
    // The first file of a revision gives its time.
    let mut first: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for (rev, time, id) in found.drain(..) {
        let entry = first.entry(rev).or_insert((time, id));
        if (time, id) < *entry {
            *entry = (time, id);
        }
    }
    let mut list: Vec<(String, (i64, i64))> = first.into_iter().collect();
    list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    list.into_iter()
        .map(|(revision, (time, _))| Revision {
            revision,
            time: rfc3339_millis(cove_store::Timestamp::from_unix_millis(time)),
        })
        .collect()
}

fn recipe_revisions_of(ver: &Ver) -> Vec<Revision> {
    newest_first(
        ver.files
            .iter()
            .filter_map(|f| match split_key(&f.composite_key)? {
                Key::Recipe(rrev) => Some((rrev.to_owned(), f.created_at.as_unix_millis(), f.id.get())),
                Key::Package { .. } => None,
            })
            .collect(),
    )
}

fn package_revisions_of(ver: &Ver, rrev: &str, id: &str) -> Vec<Revision> {
    newest_first(
        ver.files
            .iter()
            .filter_map(|f| match split_key(&f.composite_key)? {
                Key::Package { rrev: r, id: i, prev } if r == rrev && i == id => {
                    Some((prev.to_owned(), f.created_at.as_unix_millis(), f.id.get()))
                }
                _ => None,
            })
            .collect(),
    )
}

/// Parses `conaninfo.txt` into what package searches answer: `settings`, `options`, `requires`, ...
fn parse_conaninfo(text: &str) -> Value {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            sections.push((name.to_owned(), Vec::new()));
        } else if let Some((_, lines)) = sections.last_mut() {
            lines.push(line.to_owned());
        }
    }
    let mut out = Map::new();
    for (name, lines) in sections {
        if name == "recipe_hash" {
            out.insert(name, lines.first().map_or(Value::Null, |l| json!(l)));
        } else if !lines.is_empty() && lines.iter().all(|l| l.contains('=')) {
            let mut map = Map::new();
            for line in &lines {
                if let Some((k, v)) = line.split_once('=') {
                    map.insert(k.trim().to_owned(), json!(v.trim()));
                }
            }
            out.insert(name, Value::Object(map));
        } else if name == "requires" || name == "build_requires" || name == "python_requires" {
            out.insert(name, json!(lines));
        } else {
            out.insert(name, Value::Object(Map::new()));
        }
    }
    Value::Object(out)
}

// ---------------------------------------------------------------------------------------------------
// Authentication

/// `GET /v2/users/authenticate`: exchanges the Basic credentials the client sent for an opaque token (the
/// client sends it back as `Authorization: Bearer`). The registry tokens of the container registry are
/// used (`cvr_...`, one hour).
///
/// Errors: `Unauthenticated` for missing or wrong credentials, `RateLimited`.
pub async fn authenticate(
    ctx: &Ctx,
    credentials: &GitCredentials,
    client: Option<std::net::IpAddr>,
) -> Result<String, Error> {
    if matches!(credentials, GitCredentials::None) {
        return Err(Error::Unauthenticated);
    }
    let token = issue_registry_token(ctx, credentials, client).await?;
    Ok(token.token)
}

/// `GET /v2/users/check_credentials`.
///
/// Errors: `Unauthenticated` for an anonymous caller.
pub fn check_credentials(actor: &Actor) -> Result<(), Error> {
    if matches!(actor, Actor::Anonymous) {
        Err(Error::Unauthenticated)
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------------
// Files

async fn find(
    reg: &Registry<'_>,
    owner: &crate::packages::Resolved,
    reference: &Reference,
) -> Result<Ver, Error> {
    reg.version(owner, &reference.name, &reference.stored_version())
        .await
}

/// Stores one file of a recipe revision (`package` is `None`) or of a package revision.
///
/// Errors: `Invalid` (`revision`, `package_id`, `path`, `name`, ...).
#[allow(clippy::too_many_arguments)]
pub async fn upload(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: &str,
    package: Option<PackageRef<'_>>,
    path: &str,
    body: &[u8],
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.writer().await?;
    let key = match package {
        Some(package) => package_key(rrev, package)?,
        None => recipe_key(rrev)?,
    };
    if !path_ok(path) {
        return Err(invalid("path"));
    }
    let file = reg
        .put(
            &resolved,
            Put {
                package: &reference.name,
                version: &reference.stored_version(),
                metadata: &reference.metadata(),
                filename: path,
                key: &key,
                content_type: "application/octet-stream",
                lead: package.is_none() && path == "conanfile.py",
                existing: Existing::Keep,
            },
            body,
        )
        .await?;
    if package.is_some()
        && path == "conaninfo.txt"
        && let Ok(text) = std::str::from_utf8(body)
    {
        reg.set_file_property(file.id, INFO, &parse_conaninfo(text).to_string())
            .await?;
    }
    Ok(())
}

/// Opens one file of a recipe or package revision.
///
/// Errors: `NotFound`.
pub async fn download(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: &str,
    package: Option<PackageRef<'_>>,
    path: &str,
) -> Result<FileDownload, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    let key = match package {
        Some(package) => package_key(rrev, package)?,
        None => recipe_key(rrev)?,
    };
    reg.download(
        &resolved,
        &reference.name,
        &reference.stored_version(),
        path,
        &key,
    )
    .await
}

/// The files of a recipe or package revision: `{"files": {path: {}}}`.
///
/// Errors: `NotFound` for a revision without files.
pub async fn files(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: &str,
    package: Option<PackageRef<'_>>,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    let key = match package {
        Some(package) => package_key(rrev, package)?,
        None => recipe_key(rrev)?,
    };
    let ver = find(&reg, &resolved, reference).await?;
    let mut files = Map::new();
    for file in ver.files.iter().filter(|f| f.composite_key == key) {
        files.insert(file.name.clone(), json!({}));
    }
    if files.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(json!({"files": files}))
}

// ---------------------------------------------------------------------------------------------------
// Revisions

fn revision_json(revision: &Revision) -> Value {
    json!({"revision": revision.revision, "time": revision.time})
}

/// The revisions of a recipe, newest first: `{"reference": ..., "revisions": [...]}`.
///
/// Errors: `NotFound` for a recipe without files.
pub async fn recipe_revisions(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    let revisions = recipe_revisions_of(&find(&reg, &resolved, reference).await?);
    if revisions.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(json!({
        "reference": reference.text(),
        "revisions": revisions.iter().map(revision_json).collect::<Vec<_>>(),
    }))
}

/// The newest revision of a recipe: `{"revision": ..., "time": ...}`.
///
/// Errors: `NotFound`.
pub async fn latest_recipe(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    let revisions = recipe_revisions_of(&find(&reg, &resolved, reference).await?);
    revisions.first().map(revision_json).ok_or(Error::NotFound)
}

/// The revisions of a package binary, newest first.
///
/// Errors: `NotFound`.
pub async fn package_revisions(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: &str,
    id: &str,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    if !revision_ok(rrev) || !package_id_ok(id) {
        return Err(invalid("revision"));
    }
    let revisions = package_revisions_of(&find(&reg, &resolved, reference).await?, rrev, id);
    if revisions.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(json!({
        "reference": format!("{}#{rrev}:{id}", reference.text()),
        "revisions": revisions.iter().map(revision_json).collect::<Vec<_>>(),
    }))
}

/// The newest revision of a package binary.
///
/// Errors: `NotFound`.
pub async fn latest_package(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: &str,
    id: &str,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    if !revision_ok(rrev) || !package_id_ok(id) {
        return Err(invalid("revision"));
    }
    let revisions = package_revisions_of(&find(&reg, &resolved, reference).await?, rrev, id);
    revisions.first().map(revision_json).ok_or(Error::NotFound)
}

// ---------------------------------------------------------------------------------------------------
// Search

/// `GET /v2/conans/search?q=`: the recipes matching a glob pattern (`*`, `?`), as references.
pub async fn search(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    pattern: &str,
    ignore_case: bool,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    let mut results = Vec::new();
    for ver in reg.versions(&resolved, None).await? {
        if recipe_revisions_of(&ver).is_empty() {
            continue;
        }
        let meta = &ver.metadata;
        let text = |key: &str| meta.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
        let reference = Reference {
            name: ver.package.clone(),
            version: text("version"),
            user: text("user"),
            channel: text("channel"),
        };
        let shown = reference.text();
        let matched = if pattern.is_empty() {
            true
        } else if ignore_case {
            glob_match(pattern, &shown)
        } else {
            // `glob_match` ignores case; check the exact text as well.
            glob_match(pattern, &shown) && glob_exact(pattern, &shown)
        };
        if matched {
            results.push(shown);
        }
    }
    results.sort();
    results.dedup();
    Ok(json!({"results": results}))
}

/// A case-sensitive glob.
fn glob_exact(pattern: &str, text: &str) -> bool {
    fn rec(p: &[u8], t: &[u8]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some((b'*', rest)) => (0..=t.len()).any(|i| rec(rest, &t[i..])),
            Some((b'?', rest)) => !t.is_empty() && rec(rest, &t[1..]),
            Some((c, rest)) => t.first() == Some(c) && rec(rest, &t[1..]),
        }
    }
    if pattern.len() > 256 {
        return false;
    }
    rec(pattern.as_bytes(), text.as_bytes())
}

/// The package binaries of a recipe revision (the newest one when `rrev` is `None`): `{id: info}`; with
/// `list_only` the info is empty.
///
/// Errors: `NotFound`.
pub async fn search_packages(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: Option<&str>,
    list_only: bool,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.reader().await?;
    let ver = find(&reg, &resolved, reference).await?;
    let rrev = match rrev {
        Some(rrev) => {
            recipe_key(rrev)?;
            rrev.to_owned()
        }
        None => {
            recipe_revisions_of(&ver)
                .into_iter()
                .next()
                .ok_or(Error::NotFound)?
                .revision
        }
    };
    // Per package id: the newest conaninfo.txt, or none for a binary that has no such file.
    let mut newest: BTreeMap<String, (i64, i64, Option<cove_store::ids::PackageFileId>)> = BTreeMap::new();
    for file in &ver.files {
        let Some(Key::Package { rrev: r, id, .. }) = split_key(&file.composite_key) else {
            continue;
        };
        if r != rrev {
            continue;
        }
        let entry = newest.entry(id.to_owned()).or_insert((i64::MIN, i64::MIN, None));
        let order = (file.created_at.as_unix_millis(), file.id.get());
        if file.name == "conaninfo.txt" && (entry.2.is_none() || order > (entry.0, entry.1)) {
            *entry = (order.0, order.1, Some(file.id));
        }
    }
    let mut out = Map::new();
    for (id, (_, _, info_file)) in newest {
        let info = match (list_only, info_file) {
            (false, Some(file)) => reg
                .file_property(file, INFO)
                .await?
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .unwrap_or_else(|| json!({})),
            _ => json!({}),
        };
        out.insert(id, info);
    }
    if out.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(Value::Object(out))
}

// ---------------------------------------------------------------------------------------------------
// Delete

async fn delete_matching(
    reg: &Registry<'_>,
    owner: &crate::packages::Resolved,
    reference: &Reference,
    ver: &Ver,
    wanted: impl Fn(&str) -> bool,
) -> Result<(), Error> {
    let mut any = false;
    for file in ver.files.iter().filter(|f| wanted(&f.composite_key)) {
        any = true;
        // The version goes with its last file; later files of it are gone then.
        match reg
            .delete_file(
                owner,
                &reference.name,
                &reference.stored_version(),
                &file.name,
                &file.composite_key,
            )
            .await
        {
            Ok(()) | Err(Error::NotFound) => {}
            Err(other) => return Err(other),
        }
    }
    if any { Ok(()) } else { Err(Error::NotFound) }
}

/// Deletes a recipe revision with its package binaries.
///
/// Errors: `NotFound`.
pub async fn delete_recipe_revision(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: &str,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.writer().await?;
    recipe_key(rrev)?;
    let ver = find(&reg, &resolved, reference).await?;
    delete_matching(
        &reg,
        &resolved,
        reference,
        &ver,
        |key| matches!(split_key(key), Some(Key::Recipe(r) | Key::Package { rrev: r, .. }) if r == rrev),
    )
    .await
}

/// Deletes a recipe, all its revisions and package binaries.
///
/// Errors: `NotFound`.
pub async fn delete_recipe(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.writer().await?;
    find(&reg, &resolved, reference).await?;
    reg.delete_version(&resolved, &reference.name, &reference.stored_version())
        .await
}

/// Deletes the package binaries of a recipe revision (all of them, or one id, or one package revision).
///
/// Errors: `NotFound`.
pub async fn delete_packages(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    reference: &Reference,
    rrev: &str,
    id: Option<&str>,
    prev: Option<&str>,
) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Conan, owner);
    let resolved = reg.writer().await?;
    recipe_key(rrev)?;
    let ver = find(&reg, &resolved, reference).await?;
    delete_matching(&reg, &resolved, reference, &ver, |key| match split_key(key) {
        Some(Key::Package {
            rrev: r,
            id: i,
            prev: p,
        }) => r == rrev && id.is_none_or(|id| id == i) && prev.is_none_or(|prev| prev == p),
        _ => false,
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_are_validated_and_stored_with_user_and_channel() {
        let plain = Reference::parse("zlib", "1.3", "_", "_").unwrap();
        assert_eq!(plain.stored_version(), "1.3");
        assert_eq!(plain.text(), "zlib/1.3");
        let scoped = Reference::parse("zlib", "1.3", "team", "stable").unwrap();
        assert_eq!(scoped.stored_version(), "1.3@team@stable");
        assert_eq!(scoped.text(), "zlib/1.3@team/stable");
        assert!(Reference::parse("zlib", "1.3", "team", "_").is_err());
        assert!(Reference::parse("../x", "1", "_", "_").is_err());
        assert!(!path_ok("../x") && !path_ok("a//b") && path_ok("metadata/sign"));
    }

    #[test]
    fn conaninfo_becomes_the_search_info() {
        let info = parse_conaninfo(
            "[settings]\n  os=Linux\n  arch=x86_64\n\n[requires]\n  bzip2/1.0\n\n[options]\n  shared=False\n\n[recipe_hash]\n  abc\n",
        );
        assert_eq!(info["settings"]["os"], "Linux");
        assert_eq!(info["requires"], json!(["bzip2/1.0"]));
        assert_eq!(info["options"]["shared"], "False");
        assert_eq!(info["recipe_hash"], "abc");
    }

    #[test]
    fn revisions_are_ordered_by_their_first_file() {
        let list = newest_first(vec![
            ("a".into(), 1000, 1),
            ("a".into(), 5000, 3),
            ("b".into(), 2000, 2),
        ]);
        assert_eq!(list[0].revision, "b");
        assert_eq!(list[1].revision, "a");
        assert!(list[1].time.starts_with("1970-01-01T00:00:01"));
    }

    #[test]
    fn exact_globs_respect_case() {
        assert!(glob_exact("zl*", "zlib/1.3"));
        assert!(!glob_exact("ZL*", "zlib/1.3"));
        assert!(glob_exact("z?ib/*", "zlib/1.3"));
    }
}
