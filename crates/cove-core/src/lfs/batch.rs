//! The batch API: what to do with each object a client names.

use super::{MAX_BATCH_OBJECTS, Operation, is_oid, policy, require_enabled};
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::git_auth::GitAccess;
use cove_store::lfs as store;

/// One object of a batch request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectSpec {
    /// The oid.
    pub oid: String,
    /// The size in bytes.
    pub size: u64,
}

/// A batch request.
#[derive(Clone, Debug)]
pub struct BatchRequest {
    /// Download or upload.
    pub operation: Operation,
    /// The transfer adapters the client speaks; empty means `basic`.
    pub transfers: Vec<String>,
    /// The hash algorithm of the oids; absent means `sha256`.
    pub hash_algo: Option<String>,
    /// The objects.
    pub objects: Vec<ObjectSpec>,
}

/// What the client is told to do with one object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectAction {
    /// Download it with the download action.
    Download,
    /// Upload it with the upload and verify actions.
    Upload,
    /// The server has it: no action (an upload that is not needed).
    Present,
    /// It cannot be served: an HTTP status and a message, per object.
    Error {
        /// The status of the protocol (404, 413, 422).
        code: u16,
        /// A fixed text.
        message: &'static str,
    },
}

/// An object of the answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedObject {
    /// The oid.
    pub oid: String,
    /// The size.
    pub size: u64,
    /// What to do.
    pub action: ObjectAction,
}

/// The answer to a batch request.
#[derive(Clone, Debug)]
pub struct BatchPlan {
    /// The transfer adapter: always `basic`.
    pub transfer: &'static str,
    /// The objects, in the order of the request.
    pub objects: Vec<PlannedObject>,
}

/// Decides what to do with every object of the request. `access` was decided for the operation by the
/// transport ([`super::access`]).
///
/// Errors: `Conflict` [`super::lfs_codes::DISABLED`]; `Invalid` on `objects` (empty or more than
/// [`MAX_BATCH_OBJECTS`]), on `transfers` (no `basic`) and on `hash_algo` (not `sha256`).
pub async fn batch(ctx: &Ctx, access: &GitAccess, request: BatchRequest) -> Result<BatchPlan, Error> {
    require_enabled(ctx)?;
    if request.objects.len() > MAX_BATCH_OBJECTS {
        return Err(Error::invalid("objects", codes::TOO_LONG));
    }
    if !request.transfers.is_empty() && !request.transfers.iter().any(|t| t == "basic") {
        return Err(Error::invalid("transfers", codes::NOT_ALLOWED));
    }
    if request.hash_algo.as_deref().is_some_and(|h| h != "sha256") {
        return Err(Error::invalid("hash_algo", codes::NOT_ALLOWED));
    }
    let repo = access.repository.id;
    let oids: Vec<String> = request
        .objects
        .iter()
        .filter(|o| is_oid(&o.oid))
        .map(|o| o.oid.clone())
        .collect();
    let known = store::get_many(ctx.store().reader(), repo, &oids).await?;
    let (count, mut used) = store::totals(ctx.store().reader(), repo).await?;
    let _ = count;
    let policy = policy(ctx);
    let mut seen = std::collections::HashSet::new();
    let mut objects = Vec::with_capacity(request.objects.len());
    for spec in request.objects {
        let action = if !is_oid(&spec.oid) || i64::try_from(spec.size).is_err() {
            ObjectAction::Error {
                code: 422,
                message: "invalid object id or size",
            }
        } else {
            let row = known.iter().find(|r| r.oid == spec.oid);
            match (request.operation, row) {
                (Operation::Download, Some(row)) if u64::try_from(row.size) == Ok(spec.size) => {
                    ObjectAction::Download
                }
                (Operation::Download, Some(_)) => ObjectAction::Error {
                    code: 422,
                    message: "the size does not match the stored object",
                },
                (Operation::Download, None) => ObjectAction::Error {
                    code: 404,
                    message: "object does not exist",
                },
                (Operation::Upload, Some(row)) if u64::try_from(row.size) == Ok(spec.size) => {
                    ObjectAction::Present
                }
                (Operation::Upload, Some(_)) => ObjectAction::Error {
                    code: 422,
                    message: "the size does not match the stored object",
                },
                (Operation::Upload, None) => {
                    if policy.max_object_bytes > 0 && spec.size > policy.max_object_bytes {
                        ObjectAction::Error {
                            code: 413,
                            message: "the object is larger than this server accepts",
                        }
                    } else if policy.repository_quota_bytes > 0
                        && (used.max(0) as u64).saturating_add(spec.size) > policy.repository_quota_bytes
                    {
                        ObjectAction::Error {
                            code: 413,
                            message: "the repository has no room for the object (quota)",
                        }
                    } else {
                        // The same object twice in one request counts once.
                        if seen.insert(spec.oid.clone()) {
                            used = used.saturating_add(i64::try_from(spec.size).unwrap_or(i64::MAX));
                        }
                        ObjectAction::Upload
                    }
                }
            }
        };
        objects.push(PlannedObject {
            oid: spec.oid,
            size: spec.size,
            action,
        });
    }
    Ok(BatchPlan {
        transfer: "basic",
        objects,
    })
}
