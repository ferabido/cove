//! Git LFS (E19): the batch API with the basic transfer adapter, short-lived tokens for the action headers
//! and for `git-lfs-authenticate`, and the object store behind it. Developer documentation:
//! `docs/dev/lfs.md`. The transport (`cove-transport`) only translates HTTP into these functions.
//!
//! - **Storage.** An object is the content named by its SHA-256, the LFS "oid". The bytes live in the object
//!   store of the attachments (content addressed, equal content stored once); a row of `lfs_objects` says
//!   that a repository holds the object. A repository only reaches objects it has a row for, so knowing an
//!   oid gives access to nothing: an upload has to send the bytes, and the server checks that they hash to
//!   the oid before it records the row.
//! - **Access** is the access of git: a download needs read access to the code, an upload write access
//!   (`git_auth`); anonymous reads of public repositories work. Where the batch request carried
//!   credentials, the actions point back with a short-lived bearer token ([`IssuedToken`]).
//! - **Limits** ([`LfsPolicy`]): the largest object, the quota of objects per repository, the lifetime of
//!   tokens. An object that does not fit is answered per object (413), the rest of the batch goes on.
//! - **Cleanup.** The object store's cleanup job keeps every object some repository has a row for.

mod archive;
mod batch;
mod cleanup;
mod locks;
mod objects;
mod pointer;
mod remote;
mod tokens;

use std::time::Duration;

pub(crate) use archive::include_in_tar;
pub use batch::{BatchPlan, BatchRequest, ObjectAction, ObjectSpec, PlannedObject, batch};
pub use cleanup::{CLEANUP_JOB, CleanupReport, GRACE, cleanup_objects, cleanup_older_than};
pub use locks::{
    Lock, LockCreated, LockPage, LockQuery, MAX_LIST, VerifiedLocks, create_lock, force_unlock, list_locks,
    list_repository_locks, unlock, verify_locks,
};
pub(crate) use locks::{has_locks, refused_paths};
pub use objects::{
    LfsObject, LfsSummary, ObjectDownload, ObjectUpload, begin_upload, list_objects, open_object,
    presigned_download, remove_object, summary, verify_object,
};
pub(crate) use objects::{holds, open_in_repository, open_range, read_object_prefix};
pub use pointer::{Pointer, parse_pointer, pointer_text};
pub use remote::{LfsTransfer, Moved, TransferRequest, TransferResponse};
pub(crate) use remote::{fetch_after_transfer, push_before_transfer};
pub use tokens::{IssuedToken, SshAuthentication, TOKEN_PREFIX, access, authenticate, issue_token};

use crate::attachments::is_key;

/// Codes of the LFS services (field and conflict codes; interfaces translate them).
pub mod lfs_codes {
    /// LFS is switched off on this instance (`lfs.enabled`).
    pub const DISABLED: &str = "lfs_disabled";
    /// The object does not fit into the quota of the repository.
    pub const QUOTA_EXCEEDED: &str = "lfs_quota_exceeded";
    /// The path is locked by someone else.
    pub const LOCKED: &str = "lfs_locked";
    /// The path is locked already.
    pub const LOCK_EXISTS: &str = "lfs_lock_exists";
    /// The file is an LFS pointer and cannot be edited as text.
    pub const POINTER_FILE: &str = "lfs_pointer_file";
}

/// The most objects one batch request names.
pub const MAX_BATCH_OBJECTS: usize = 1000;

/// What the LFS services need to know of the limits (`lfs.*` settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LfsPolicy {
    /// Whether LFS is served at all.
    pub enabled: bool,
    /// The largest object in bytes; 0: no limit.
    pub max_object_bytes: u64,
    /// The most bytes of objects one repository may hold; 0: no limit.
    pub repository_quota_bytes: u64,
    /// How long the bearer tokens of the actions and of `git-lfs-authenticate` live.
    pub token_ttl: Duration,
    /// Tar archives (`.tar`, `.tar.gz`) carry the content of LFS files the repository holds in place of
    /// their pointers (E19.5). Zip archives always carry the pointers.
    pub archive_include: bool,
}

impl Default for LfsPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_object_bytes: 0,
            repository_quota_bytes: 0,
            token_ttl: Duration::from_secs(15 * 60),
            archive_include: false,
        }
    }
}

/// What the context keeps for LFS: the policy and the live tokens.
pub(crate) struct LfsState {
    pub(crate) policy: LfsPolicy,
    pub(crate) tokens: tokens::TokenTable,
}

impl LfsState {
    pub(crate) fn new(policy: LfsPolicy) -> Self {
        Self {
            policy,
            tokens: tokens::TokenTable::default(),
        }
    }
}

/// What the client wants to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// `download`: needs read access.
    Download,
    /// `upload`: needs write access.
    Upload,
}

impl Operation {
    /// The word of the protocol.
    pub fn as_str(self) -> &'static str {
        match self {
            Operation::Download => "download",
            Operation::Upload => "upload",
        }
    }

    /// Reads the word of the protocol.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "download" => Some(Operation::Download),
            "upload" => Some(Operation::Upload),
            _ => None,
        }
    }

    /// What it needs on the repository.
    pub fn need(self) -> crate::git_auth::GitNeed {
        match self {
            Operation::Download => crate::git_auth::GitNeed::Fetch,
            Operation::Upload => crate::git_auth::GitNeed::Push,
        }
    }
}

/// Whether `oid` is a SHA-256 in lowercase hexadecimal.
pub fn is_oid(oid: &str) -> bool {
    is_key(oid)
}

pub(crate) fn policy(ctx: &crate::Ctx) -> &LfsPolicy {
    &ctx.files().lfs().policy
}

pub(crate) fn require_enabled(ctx: &crate::Ctx) -> Result<(), crate::Error> {
    if policy(ctx).enabled {
        Ok(())
    } else {
        Err(crate::Error::conflict(lfs_codes::DISABLED))
    }
}
