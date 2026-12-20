//! Signatures of commits and tags and signing of the commits the server creates (E20.5, E20.6).
//!
//! The library hands out the signature and the exact bytes it signs ([`ferabido::SignedPayload`]); `cove-core`
//! verifies them in-process against the registered keys. No program (`gpg`, `ssh-keygen`) is run. For a
//! push still in quarantine the commit is read from the push's object database and split by the same
//! function the library uses ([`ferabido_porcelain::signature::commit_signature`]).
//!
//! Signing goes the other way: a [`SignFn`] gets the bytes of a new commit and returns the armored
//! signature; [`RepoStorage::with_signer`] makes every commit the storage creates carry it.

use std::sync::Arc;

use crate::executor::Deadline;
use crate::{GitError, RepoKey, RepoStorage};

/// Signs the bytes of a commit and returns the armored signature (`-----BEGIN SSH SIGNATURE-----...`).
pub type SignFn = Arc<dyn Fn(&[u8]) -> Result<Vec<u8>, String> + Send + Sync>;

/// The format of a signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureFormat {
    /// An armored OpenPGP signature.
    OpenPgp,
    /// An SSH signature (`ssh-keygen -Y sign`).
    Ssh,
    /// An S/MIME signature (not verified by the forge).
    X509,
    /// Something else.
    Unknown,
}

/// A signature and the bytes it signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSignature {
    /// The format.
    pub format: SignatureFormat,
    /// The armored signature.
    pub signature: Vec<u8>,
    /// The signed bytes.
    pub payload: Vec<u8>,
}

/// What kind of object was signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedKind {
    /// A commit.
    Commit,
    /// An annotated tag.
    Tag,
}

/// A commit or an annotated tag with its signature, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedObject {
    /// The object id (hex).
    pub id: String,
    /// Commit or tag.
    pub kind: SignedKind,
    /// The signature; `None` when the object is not signed.
    pub signature: Option<RawSignature>,
    /// The address of the committer (of the tagger for a tag).
    pub committer_email: String,
    /// The address of the author (the tagger for a tag).
    pub author_email: String,
}

fn format_of(format: ferabido::SignatureFormat) -> SignatureFormat {
    match format {
        ferabido::SignatureFormat::OpenPgp => SignatureFormat::OpenPgp,
        ferabido::SignatureFormat::Ssh => SignatureFormat::Ssh,
        ferabido::SignatureFormat::X509 => SignatureFormat::X509,
        _ => SignatureFormat::Unknown,
    }
}

fn email(who: &ferabido::Signature) -> String {
    String::from_utf8_lossy(&who.email).into_owned()
}

fn raw(signed: ferabido::SignedPayload) -> RawSignature {
    let format = format_of(signed.format());
    let (signature, payload) = signed.into_parts();
    RawSignature {
        format,
        signature,
        payload,
    }
}

/// Classifies the signature text of a raw commit read from a push quarantine.
#[must_use]
pub(crate) fn detect(signature: &[u8]) -> SignatureFormat {
    let head = String::from_utf8_lossy(&signature[..signature.len().min(64)]).into_owned();
    if head.starts_with("-----BEGIN PGP SIGNATURE-----") {
        SignatureFormat::OpenPgp
    } else if head.starts_with("-----BEGIN SSH SIGNATURE-----") {
        SignatureFormat::Ssh
    } else if head.starts_with("-----BEGIN SIGNED MESSAGE-----") {
        SignatureFormat::X509
    } else {
        SignatureFormat::Unknown
    }
}

/// The signature of a raw commit (its content, not the object with header).
pub(crate) fn split_raw_commit(hash: ferabido::HashKind, data: &[u8]) -> Option<RawSignature> {
    let (payload, signature) = ferabido_porcelain::signature::commit_signature(hash, data)?;
    Some(RawSignature {
        format: detect(&signature),
        signature,
        payload,
    })
}

impl RepoStorage {
    /// This storage, but every commit it creates (commit service, merges, branch updates, patches) is
    /// signed with `signer`. A rebase replays commits and is not signed.
    #[must_use]
    pub fn with_signer(&self, signer: SignFn) -> RepoStorage {
        let mut storage = self.clone();
        storage.signer = Some(signer);
        storage
    }

    /// The commits or annotated tags with these ids and their signatures, in the order asked: `None`
    /// for an id that is unknown or is neither a commit nor a tag. One call, no walk.
    ///
    /// # Errors
    /// [`GitError::NotFound`], [`GitError::DeadlineExceeded`], [`GitError::Closed`].
    pub async fn signed_objects(
        &self,
        id: impl Into<RepoKey>,
        ids: Vec<String>,
        deadline: impl Into<Deadline>,
    ) -> Result<Vec<Option<SignedObject>>, GitError> {
        let key = id.into();
        self.executor()
            .with_repo(
                key,
                self.path(key),
                "signed_objects",
                deadline,
                move |repo, cancel| {
                    let mut out = Vec::with_capacity(ids.len());
                    for hex in &ids {
                        crate::code::check_cancel(cancel)?;
                        let Ok(oid) = ferabido::ObjectId::from_hex(repo.object_format(), hex.as_bytes())
                        else {
                            out.push(None);
                            continue;
                        };
                        if let Ok(commit) = repo.find_commit(&oid) {
                            let signature = repo
                                .commit_signature(&oid)
                                .map_err(|e| GitError::Library(e.to_string()))?
                                .map(raw);
                            out.push(Some(SignedObject {
                                id: hex.clone(),
                                kind: SignedKind::Commit,
                                signature,
                                committer_email: email(&commit.committer),
                                author_email: email(&commit.author),
                            }));
                        } else if let Ok(tag) = repo.find_tag(&oid) {
                            let signature = repo
                                .tag_signature(&oid)
                                .map_err(|e| GitError::Library(e.to_string()))?
                                .map(raw);
                            let who = tag.tagger.as_ref().map(email).unwrap_or_default();
                            out.push(Some(SignedObject {
                                id: hex.clone(),
                                kind: SignedKind::Tag,
                                signature,
                                committer_email: who.clone(),
                                author_email: who,
                            }));
                        } else {
                            out.push(None);
                        }
                    }
                    Ok(out)
                },
            )
            .await
    }
}

/// Adds the signer to a new commit.
pub(crate) fn sign_new(new: ferabido::NewCommit, signer: Option<&SignFn>) -> ferabido::NewCommit {
    match signer {
        Some(sign) => {
            let sign = Arc::clone(sign);
            new.sign(Box::new(move |payload: &[u8]| sign(payload)))
        }
        None => new,
    }
}
