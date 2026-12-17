//! Go modules (E23.10): a module proxy under `/api/packages/{owner}/go` (the GOPROXY protocol: `list`,
//! `.info`, `.mod`, `.zip`, `@latest`) and the upload of module ZIP files (`PUT /upload`).
//!
//! The package name is the module path (case-decoded), the version is the `v` version. A version has the
//! files `{version}.zip` and `{version}.mod`.

use serde_json::{Value, json};

use super::util::{MAX_MEMBER, Zip, compare_versions, rfc3339};
use super::{Put, Registry, exists, invalid};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::packages::blobs::{Existing, StagedBlob};
use crate::packages::{FileDownload, PackageType};

/// Decodes the case encoding of module paths and versions in URLs (`!a` is `A`). `None` for an invalid one.
pub fn unescape(path: &str) -> Option<String> {
    let mut out = String::with_capacity(path.len());
    let mut bang = false;
    for c in path.chars() {
        if bang {
            if !c.is_ascii_lowercase() {
                return None;
            }
            out.push(c.to_ascii_uppercase());
            bang = false;
        } else if c == '!' {
            bang = true;
        } else if c.is_ascii_uppercase() {
            return None;
        } else {
            out.push(c);
        }
    }
    (!bang).then_some(out)
}

fn valid_module(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && !path.ends_with('/')
        && path.split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~'))
        })
}

/// A version like `v1.2.3`, `v1.2.3-rc.1`, `v0.0.0-20200101000000-abcdef123456`, with optional `+meta`.
pub fn valid_version(version: &str) -> bool {
    let Some(rest) = version.strip_prefix('v') else {
        return false;
    };
    let core = rest.split(['-', '+']).next().unwrap_or("");
    let numbers: Vec<&str> = core.split('.').collect();
    version.len() <= 128
        && numbers.len() <= 3
        && !numbers.is_empty()
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

fn module_directive(go_mod: &str) -> Option<String> {
    go_mod.lines().find_map(|line| {
        let line = line.trim();
        let rest = line.strip_prefix("module")?;
        if !rest.starts_with([' ', '\t']) {
            return None;
        }
        Some(rest.trim().trim_matches('"').to_owned())
    })
}

/// Uploads a module ZIP (`PUT /upload`): every member is `{module}@{version}/...`.
///
/// Errors: `Invalid` (`body`, `module`, `version`), `Conflict` for a version that exists.
pub async fn upload(ctx: &Ctx, actor: &Actor, owner: &str, body: &[u8]) -> Result<(), Error> {
    let reg = Registry::new(ctx, actor, PackageType::Go, owner);
    let resolved = reg.writer().await?;
    let zip = Zip::open(body).ok_or_else(|| invalid("body"))?;
    let first = zip.entries.first().ok_or_else(|| invalid("body"))?;
    let at = first.name.find('@').ok_or_else(|| invalid("module"))?;
    let slash = first.name[at..]
        .find('/')
        .map(|p| at + p)
        .ok_or_else(|| invalid("body"))?;
    let prefix = &first.name[..slash];
    let (module, version) = (&prefix[..at], &prefix[at + 1..]);
    if !valid_module(module) || !valid_version(version) {
        return Err(invalid("version"));
    }
    let slash = format!("{prefix}/");
    if zip
        .entries
        .iter()
        .any(|e| !e.name.starts_with(&slash) || e.name.contains(".."))
    {
        return Err(invalid("body"));
    }
    let go_mod = match zip.entries.iter().find(|e| e.name == format!("{slash}go.mod")) {
        Some(entry) => zip.read(entry, MAX_MEMBER).ok_or_else(|| invalid("go.mod"))?,
        None => format!("module {module}\n").into_bytes(),
    };
    let declared = std::str::from_utf8(&go_mod).ok().and_then(module_directive);
    if declared.as_deref().is_some_and(|d| d != module) {
        return Err(invalid("module"));
    }
    if reg.version(&resolved, module, version).await.is_ok() {
        return Err(exists());
    }
    let staged = StagedBlob::from_bytes(ctx, body).await?;
    let metadata = json!({"module": module});
    reg.put_staged(
        &resolved,
        Put {
            package: module,
            version,
            metadata: &metadata,
            filename: &format!("{version}.zip"),
            key: "",
            content_type: "application/zip",
            lead: true,
            existing: Existing::Conflict,
        },
        &staged,
    )
    .await?;
    reg.put(
        &resolved,
        Put {
            package: module,
            version,
            metadata: &metadata,
            filename: &format!("{version}.mod"),
            key: "",
            content_type: "text/plain",
            lead: false,
            existing: Existing::Keep,
        },
        &go_mod,
    )
    .await?;
    Ok(())
}

/// `GET {module}/@v/list`: the versions, one per line.
pub async fn list(ctx: &Ctx, actor: &Actor, owner: &str, module: &str) -> Result<String, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Go, owner);
    let resolved = reg.reader().await?;
    let mut vers = reg.versions(&resolved, Some(module)).await?;
    if vers.is_empty() {
        return Err(Error::NotFound);
    }
    vers.sort_by(|a, b| compare_versions(&a.version, &b.version));
    Ok(vers.iter().map(|v| format!("{}\n", v.version)).collect())
}

/// `GET {module}/@v/{version}.info` and `GET {module}/@latest`; `version` `None` is the latest.
pub async fn info(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    module: &str,
    version: Option<&str>,
) -> Result<Value, Error> {
    let reg = Registry::new(ctx, actor, PackageType::Go, owner);
    let resolved = reg.reader().await?;
    let ver = match version {
        Some(v) => reg.version(&resolved, module, v).await?,
        None => reg
            .versions(&resolved, Some(module))
            .await?
            .into_iter()
            .max_by(|a, b| {
                // Releases over pre-releases, then by version.
                let pa = super::util::is_prerelease(&a.version);
                let pb = super::util::is_prerelease(&b.version);
                pb.cmp(&pa).then_with(|| compare_versions(&a.version, &b.version))
            })
            .ok_or(Error::NotFound)?,
    };
    Ok(json!({"Version": ver.version, "Time": rfc3339(ver.created_at)}))
}

/// `GET {module}/@v/{version}.mod` or `.zip`.
pub async fn file(
    ctx: &Ctx,
    actor: &Actor,
    owner: &str,
    module: &str,
    version: &str,
    extension: &str,
) -> Result<FileDownload, Error> {
    if !matches!(extension, "mod" | "zip") {
        return Err(Error::NotFound);
    }
    let reg = Registry::new(ctx, actor, PackageType::Go, owner);
    let resolved = reg.reader().await?;
    reg.download(&resolved, module, version, &format!("{version}.{extension}"), "")
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_versions() {
        assert_eq!(
            unescape("github.com/!azure/x").as_deref(),
            Some("github.com/Azure/x")
        );
        assert_eq!(unescape("github.com/Azure"), None);
        assert!(valid_module("example.com/m/v2"));
        assert!(!valid_module("example.com//m"));
        assert!(valid_version("v1.2.3"));
        assert!(valid_version("v0.0.0-20200101000000-abcdef123456"));
        assert!(!valid_version("1.2.3"));
        assert!(!valid_version("v1.2.x"));
        assert_eq!(
            module_directive("// c\nmodule \"example.com/m\"\n").as_deref(),
            Some("example.com/m")
        );
    }
}
