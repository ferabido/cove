//! Verification of the signatures of commits and tags (E20.5), in-process: OpenPGP ([`super::openpgp`]) and
//! SSH signatures (`ssh-key`), against the registered keys. The signed bytes come from the library
//! (`cove_git::signature`); no program is run.
//!
//! # Result
//!
//! [`SignatureStatus`] has a `state` (`verified`, `unverified`, `unsigned`) and a `reason` code:
//!
//! | reason | state | meaning |
//! |---|---|---|
//! | `valid` | verified | the signature matches a registered key of an active user |
//! | `instance_key` | verified | the instance's own key signed (merges and web edits, E20.6) |
//! | `unsigned` | unsigned | no signature |
//! | `unknown_key` | unverified | no registered key carries the signature's key id |
//! | `bad_signature` | unverified | a registered key, but the signature does not match |
//! | `expired_key` / `revoked_key` / `not_yet_valid_key` / `key_not_for_signing` | unverified | the key could not sign at the time the signature says |
//! | `email_mismatch` | unverified | trust model `committer`: the committer's address is not a verified address of the key's owner |
//! | `signer_disabled` | unverified | the key's owner is disabled |
//! | `unsupported_format` / `unsupported_algorithm` / `malformed` | unverified | outside what is verified |
//!
//! # Cache
//!
//! Results are kept by object id and the version of the key set (raised by every change of keys, verified
//! addresses and trust model). A result of another version is recomputed. Unsigned objects are not cached.

use std::collections::HashMap;

use cove_git::signature::{RawSignature, SignatureFormat, SignedKind, SignedObject};
use cove_store::signing::{self as store, CachedResult};
use serde::Serialize;
use ssh_key::{HashAlg, SshSig};

use super::openpgp::{self, KeyState, PublicKey, hex_lower};
use super::settings::{self, TrustModel};
use crate::RepoId;
use crate::actor::Actor;
use crate::code::{GIT_TIMEOUT, authorize, git_error};
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::repos::RepoRef;

/// The most objects one call verifies.
pub const MAX_VERIFY_OBJECTS: usize = 100;

/// The state of a signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureState {
    /// Signed, and the signature checks out against a registered key.
    Verified,
    /// Signed, but not verified: see the reason.
    Unverified,
    /// Not signed.
    Unsigned,
}

impl SignatureState {
    /// The word as stored.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Unverified => "unverified",
            Self::Unsigned => "unsigned",
        }
    }
    fn parse(text: &str) -> Self {
        match text {
            "verified" => Self::Verified,
            "unsigned" => Self::Unsigned,
            _ => Self::Unverified,
        }
    }
}

/// The user whose key signed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Signer {
    /// The user id.
    pub user_id: i64,
    /// The login (empty when the user is gone).
    pub login: String,
}

/// The outcome of verifying one object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SignatureStatus {
    /// The object (hex).
    pub object: String,
    /// `commit` or `tag`.
    pub kind: &'static str,
    /// The state.
    pub state: SignatureState,
    /// The reason code, see the module documentation.
    pub reason: String,
    /// `openpgp`, `ssh` or `x509`; absent for unsigned objects.
    pub format: Option<String>,
    /// The user whose key signed (absent for the instance key and for unknown keys).
    pub signer: Option<Signer>,
    /// The fingerprint of the key that signed.
    pub key_fingerprint: Option<String>,
    /// When the signature says it was made (OpenPGP only), Unix seconds.
    pub signed_at: Option<i64>,
}

impl SignatureStatus {
    /// Whether the signature is verified.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.state == SignatureState::Verified
    }
}

struct Outcome {
    state: SignatureState,
    reason: &'static str,
    signer_user: Option<i64>,
    fingerprint: Option<String>,
    signed_at: Option<i64>,
}

impl Outcome {
    fn fail(reason: &'static str) -> Self {
        Outcome {
            state: SignatureState::Unverified,
            reason,
            signer_user: None,
            fingerprint: None,
            signed_at: None,
        }
    }
}

fn format_name(format: SignatureFormat) -> &'static str {
    match format {
        SignatureFormat::OpenPgp => "openpgp",
        SignatureFormat::Ssh => "ssh",
        SignatureFormat::X509 => "x509",
        SignatureFormat::Unknown => "unknown",
    }
}

/// Whether the owner of the key passes the trust model for this committer.
async fn passes_trust(
    ctx: &Ctx,
    trust: TrustModel,
    candidate: &store::Candidate,
    committer: &str,
) -> Result<bool, Error> {
    if trust == TrustModel::Collaborator {
        return Ok(true);
    }
    let committer = committer.trim().to_ascii_lowercase();
    if candidate.key.kind == "openpgp" {
        let emails = store::emails_of(ctx.store().reader(), candidate.key.id).await?;
        let verified = store::verified_addresses(ctx.store().reader(), candidate.key.user_id).await?;
        Ok(emails.iter().any(|e| e.email == committer) && verified.contains(&committer))
    } else {
        let verified = store::verified_addresses(ctx.store().reader(), candidate.key.user_id).await?;
        Ok(verified.contains(&committer))
    }
}

async fn verify_openpgp(
    ctx: &Ctx,
    trust: TrustModel,
    object: &SignedObject,
    raw: &RawSignature,
) -> Result<Outcome, Error> {
    let Ok(sig) = openpgp::parse_detached(&raw.signature) else {
        return Ok(Outcome::fail("malformed"));
    };
    let signed_at = sig.created.unwrap_or(0);
    let mut best = Outcome::fail("unknown_key");
    for id in sig.issuer_key_ids() {
        let candidates = store::candidates(ctx.store().reader(), &hex_lower(&id)).await?;
        for candidate in candidates.into_iter().filter(|c| c.key.kind == "openpgp") {
            let Ok(key) = PublicKey::parse(&candidate.key.public_key) else {
                continue;
            };
            let Some((packet, state)) = key.signer(&id, signed_at) else {
                continue;
            };
            let failed = |reason: &'static str| Outcome {
                state: SignatureState::Unverified,
                reason,
                signer_user: Some(candidate.key.user_id.get()),
                fingerprint: Some(candidate.key.fingerprint.clone()),
                signed_at: Some(i64::from(signed_at)),
            };
            if state != KeyState::Usable {
                best = failed(match state {
                    KeyState::Expired => "expired_key",
                    KeyState::Revoked => "revoked_key",
                    KeyState::NotYetValid => "not_yet_valid_key",
                    _ => "key_not_for_signing",
                });
                continue;
            }
            match openpgp::verify_detached(&sig, packet, &raw.payload) {
                Ok(()) => {}
                Err(openpgp::PgpError::Unsupported) => {
                    best = failed("unsupported_algorithm");
                    continue;
                }
                Err(_) => {
                    best = failed("bad_signature");
                    continue;
                }
            }
            if candidate.owner_state != "active" {
                best = failed("signer_disabled");
                continue;
            }
            if !passes_trust(ctx, trust, &candidate, &object.committer_email).await? {
                best = failed("email_mismatch");
                continue;
            }
            return Ok(Outcome {
                state: SignatureState::Verified,
                reason: "valid",
                signer_user: Some(candidate.key.user_id.get()),
                fingerprint: Some(candidate.key.fingerprint),
                signed_at: Some(i64::from(signed_at)),
            });
        }
    }
    Ok(best)
}

async fn verify_ssh(
    ctx: &Ctx,
    trust: TrustModel,
    object: &SignedObject,
    raw: &RawSignature,
) -> Result<Outcome, Error> {
    let Ok(text) = std::str::from_utf8(&raw.signature) else {
        return Ok(Outcome::fail("malformed"));
    };
    let Ok(sig) = SshSig::from_pem(text) else {
        return Ok(Outcome::fail("malformed"));
    };
    if sig.namespace() != "git" {
        return Ok(Outcome::fail("bad_signature"));
    }
    let public = ssh_key::PublicKey::from(sig.public_key().clone());
    let fingerprint = public.fingerprint(HashAlg::Sha256).to_string();
    let valid = public.verify("git", &raw.payload, &sig).is_ok();
    if settings::instance_fingerprint(ctx).await?.as_deref() == Some(fingerprint.as_str()) {
        return Ok(if valid {
            Outcome {
                state: SignatureState::Verified,
                reason: "instance_key",
                signer_user: None,
                fingerprint: Some(fingerprint),
                signed_at: None,
            }
        } else {
            Outcome::fail("bad_signature")
        });
    }
    let candidates = store::candidates(ctx.store().reader(), &fingerprint).await?;
    let Some(candidate) = candidates.into_iter().find(|c| c.key.kind == "ssh") else {
        return Ok(Outcome {
            fingerprint: Some(fingerprint),
            ..Outcome::fail("unknown_key")
        });
    };
    let failed = |reason: &'static str| Outcome {
        state: SignatureState::Unverified,
        reason,
        signer_user: Some(candidate.key.user_id.get()),
        fingerprint: Some(fingerprint.clone()),
        signed_at: None,
    };
    if !valid {
        return Ok(failed("bad_signature"));
    }
    if candidate.owner_state != "active" {
        return Ok(failed("signer_disabled"));
    }
    if !passes_trust(ctx, trust, &candidate, &object.committer_email).await? {
        return Ok(failed("email_mismatch"));
    }
    Ok(Outcome {
        state: SignatureState::Verified,
        reason: "valid",
        signer_user: Some(candidate.key.user_id.get()),
        fingerprint: Some(fingerprint),
        signed_at: None,
    })
}

async fn compute(ctx: &Ctx, trust: TrustModel, object: &SignedObject) -> Result<Outcome, Error> {
    let Some(raw) = &object.signature else {
        return Ok(Outcome {
            state: SignatureState::Unsigned,
            reason: "unsigned",
            signer_user: None,
            fingerprint: None,
            signed_at: None,
        });
    };
    match raw.format {
        SignatureFormat::OpenPgp => verify_openpgp(ctx, trust, object, raw).await,
        SignatureFormat::Ssh => verify_ssh(ctx, trust, object, raw).await,
        _ => Ok(Outcome::fail("unsupported_format")),
    }
}

async fn login_of(ctx: &Ctx, user: i64) -> String {
    cove_store::users::get(ctx.store().reader(), cove_store::ids::UserId::new(user))
        .await
        .ok()
        .flatten()
        .map(|u| u.name)
        .unwrap_or_default()
}

/// The version of the set of registered keys; it changes whenever a key, an address or the trust model
/// does, so a page that shows a verification can use it in its `ETag`.
pub async fn key_set_version(ctx: &Ctx) -> Result<i64, Error> {
    Ok(store::key_set_version(ctx.store().reader()).await?)
}

/// Verifies objects of a repository (no permission check: for callers that have decided access), using
/// and filling the cache. The result has one entry per id, in order; ids that are neither a commit nor a
/// tag are `None`.
pub(crate) async fn verify_objects(
    ctx: &Ctx,
    repo: RepoId,
    ids: &[String],
) -> Result<Vec<Option<SignatureStatus>>, Error> {
    let version = store::key_set_version(ctx.store().reader()).await?;
    let trust = settings::load(ctx).await?.trust_model;
    let cached: HashMap<String, CachedResult> = store::cached(ctx.store().reader(), ids, version)
        .await?
        .into_iter()
        .map(|c| (c.object_id.clone(), c))
        .collect();
    let missing: Vec<String> = ids.iter().filter(|i| !cached.contains_key(*i)).cloned().collect();
    let mut found: HashMap<String, SignedObject> = HashMap::new();
    if !missing.is_empty() {
        let objects = ctx
            .repos()
            .signed_objects(repo.get(), missing.clone(), library_deadline(GIT_TIMEOUT))
            .await
            .map_err(|e| git_error(repo, "read signatures", e))?;
        for object in objects.into_iter().flatten() {
            found.insert(object.id.clone(), object);
        }
    }
    let mut to_cache = Vec::new();
    let mut out = Vec::with_capacity(ids.len());
    let mut names: HashMap<i64, String> = HashMap::new();
    for id in ids {
        let status = if let Some(hit) = cached.get(id) {
            // The kind is not cached: signed results are only cached for commits and tags alike.
            let kind = if found.get(id).is_some_and(|o| o.kind == SignedKind::Tag) {
                "tag"
            } else {
                "commit"
            };
            Some((hit.clone(), kind, hit.signer_user_id))
        } else if let Some(object) = found.get(id) {
            let outcome = compute(ctx, trust, object).await?;
            let row = CachedResult {
                object_id: id.clone(),
                key_set_version: version,
                state: outcome.state.as_str().to_owned(),
                reason: outcome.reason.to_owned(),
                format: object
                    .signature
                    .as_ref()
                    .map(|s| format_name(s.format).to_owned()),
                signer_user_id: outcome.signer_user,
                key_fingerprint: outcome.fingerprint.clone(),
                signed_at: outcome.signed_at,
                checked_at: ctx.now(),
            };
            if outcome.state != SignatureState::Unsigned {
                to_cache.push(row.clone());
            }
            let kind = if object.kind == SignedKind::Tag {
                "tag"
            } else {
                "commit"
            };
            Some((row, kind, outcome.signer_user))
        } else {
            None
        };
        match status {
            None => out.push(None),
            Some((row, kind, user)) => {
                let signer = match user {
                    Some(user) => {
                        if let std::collections::hash_map::Entry::Vacant(slot) = names.entry(user) {
                            slot.insert(login_of(ctx, user).await);
                        }
                        Some(Signer {
                            user_id: user,
                            login: names[&user].clone(),
                        })
                    }
                    None => None,
                };
                out.push(Some(SignatureStatus {
                    object: id.clone(),
                    kind,
                    state: SignatureState::parse(&row.state),
                    reason: row.reason,
                    format: row.format,
                    signer,
                    key_fingerprint: row.key_fingerprint,
                    signed_at: row.signed_at,
                }));
            }
        }
    }
    if !to_cache.is_empty() {
        let mut tx = ctx.store().write().await?;
        for row in &to_cache {
            store::put_cached(&mut tx, row).await?;
        }
        let cutoff = cove_store::Timestamp::from_unix_millis(ctx.now().as_unix_millis() - 30 * 86_400_000);
        store::purge_cached(&mut tx, cutoff).await?;
        tx.commit().await.map_err(Error::from)?;
    }
    Ok(out)
}

/// Input of [`verify_signatures`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifySignatures {
    /// The repository.
    pub repo: RepoRef,
    /// Commit ids or annotated-tag object ids (hex).
    pub objects: Vec<String>,
}

/// Verifies the signatures of commits and annotated tags of a repository the actor may read.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `objects` (`required`,
/// `out_of_range` over [`MAX_VERIFY_OBJECTS`], `invalid`); `DeadlineExceeded`.
pub async fn verify_signatures(
    ctx: &Ctx,
    actor: &Actor,
    input: VerifySignatures,
) -> Result<Vec<SignatureStatus>, Error> {
    let granted = authorize(ctx, actor, &input.repo).await?;
    if input.objects.is_empty() {
        return Err(Error::invalid("objects", crate::error::codes::REQUIRED));
    }
    if input.objects.len() > MAX_VERIFY_OBJECTS {
        return Err(Error::invalid("objects", crate::error::codes::OUT_OF_RANGE));
    }
    if input
        .objects
        .iter()
        .any(|o| !matches!(o.len(), 40 | 64) || !o.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    {
        return Err(Error::invalid("objects", crate::error::codes::INVALID));
    }
    let results = verify_objects(ctx, granted.row().id, &input.objects).await?;
    Ok(results.into_iter().flatten().collect())
}

/// Verifies the signature of one revision (branch, tag or commit): an annotated tag is verified as a tag
/// (its own signature), anything else as the commit it names.
///
/// Errors: as [`verify_signatures`], and `Invalid` on `revision`.
pub async fn verify_revision(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    revision: &str,
) -> Result<SignatureStatus, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let tag_object = ctx
        .repos()
        .list_references(
            id.get(),
            cove_git::code::ListReferences {
                contains: Some(revision.to_owned()),
                ..cove_git::code::ListReferences::new(cove_git::code::RefKind::Tag, 50)
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .ok()
        .and_then(|list| {
            list.items
                .into_iter()
                .find(|r| r.name == revision)
                .and_then(|r| r.tag_object.map(|o| o.to_hex()))
        });
    let object = match tag_object {
        Some(tag) => tag,
        None => {
            let resolved = ctx
                .repos()
                .resolve_revision(id.get(), revision, library_deadline(GIT_TIMEOUT))
                .await
                .map_err(|e| git_error(id, "resolve a revision", e))?;
            resolved.commit.to_hex()
        }
    };
    let mut all = verify_objects(ctx, id, std::slice::from_ref(&object)).await?;
    all.pop().flatten().ok_or(Error::NotFound)
}

/// Verifies objects that were read already (the commits of a push in quarantine), without the cache.
pub(crate) async fn verify_signed_objects(
    ctx: &Ctx,
    objects: &[SignedObject],
) -> Result<Vec<SignatureStatus>, Error> {
    let trust = settings::load(ctx).await?.trust_model;
    let mut out = Vec::with_capacity(objects.len());
    for object in objects {
        let outcome = compute(ctx, trust, object).await?;
        out.push(SignatureStatus {
            object: object.id.clone(),
            kind: if object.kind == SignedKind::Tag {
                "tag"
            } else {
                "commit"
            },
            state: outcome.state,
            reason: outcome.reason.to_owned(),
            format: object
                .signature
                .as_ref()
                .map(|s| format_name(s.format).to_owned()),
            signer: None,
            key_fingerprint: outcome.fingerprint,
            signed_at: outcome.signed_at,
        });
    }
    Ok(out)
}
