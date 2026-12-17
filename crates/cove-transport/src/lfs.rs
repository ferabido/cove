//! Git LFS over HTTP (E19.1): the batch API and the basic transfer adapter at
//! `/{owner}/{repo}[.git]/info/lfs/...`.
//!
//! | Route | What |
//! |---|---|
//! | `POST objects/batch` | which objects to upload or download, with the actions (hrefs, headers) |
//! | `GET objects/{oid}` | the content of an object (download action) |
//! | `PUT objects/{oid}/{size}` | the content of an object (upload action), streamed |
//! | `POST verify` | the verify action after an upload |
//! | `POST locks`, `GET locks`, `POST locks/verify`, `POST locks/{id}/unlock` | the locks API (E19.3) |
//!
//! This module translates HTTP into [`cove_core::lfs`] and back. It decides nothing: access (the
//! credentials of git or a short-lived bearer token), limits and the quota are the service's, and its
//! refusals become the statuses the LFS specification names. Bodies and answers are
//! `application/vnd.git-lfs+json`.

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use cove_core::git_auth::GitAccess;
use cove_core::lfs::{self, BatchRequest, ObjectAction, ObjectSpec, Operation};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::auth;

const LFS_JSON: &str = "application/vnd.git-lfs+json";

/// The largest JSON body of a batch, verify or lock request.
const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

/// The routes of LFS, to be merged into the application's router.
pub fn router(ctx: Ctx) -> Router {
    Router::new()
        .route("/{owner}/{repo}/info/lfs/objects/batch", post(batch))
        .route("/{owner}/{repo}/info/lfs/objects/{oid}", get(download))
        .route("/{owner}/{repo}/info/lfs/objects/{oid}/{size}", put(upload))
        .route("/{owner}/{repo}/info/lfs/verify", post(verify))
        .route(
            "/{owner}/{repo}/info/lfs/locks",
            post(create_lock).get(list_locks),
        )
        .route("/{owner}/{repo}/info/lfs/locks/verify", post(verify_locks))
        .route("/{owner}/{repo}/info/lfs/locks/{id}/unlock", post(unlock))
        .with_state(ctx)
}

/// The repository name of the path: without the optional `.git`.
pub(crate) fn repo_name(segment: &str) -> &str {
    segment.strip_suffix(".git").unwrap_or(segment)
}

/// A JSON answer with the LFS media type.
pub(crate) fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut response = (status, body.to_string()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(LFS_JSON));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) fn message(status: StatusCode, text: &str) -> Response {
    json_response(status, &json!({ "message": text }))
}

/// The answer for a refusal of the service: the access errors as for git, the rest as the specification
/// asks (413 for too large, 422 for bad input, 501 for LFS switched off).
pub(crate) fn error_response(ctx: &Ctx, error: &Error) -> Response {
    use cove_core::codes;
    match error {
        Error::Conflict {
            code: lfs::lfs_codes::DISABLED,
        } => message(
            StatusCode::NOT_IMPLEMENTED,
            "Git LFS is not enabled on this server",
        ),
        Error::Conflict {
            code: lfs::lfs_codes::QUOTA_EXCEEDED,
        } => message(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the repository has no room for the object (quota)",
        ),
        Error::Conflict {
            code: lfs::lfs_codes::LOCKED,
        } => message(StatusCode::FORBIDDEN, "the path is locked by someone else"),
        Error::Conflict { .. } => message(StatusCode::FORBIDDEN, "forbidden"),
        Error::Invalid { fields } if fields.iter().any(|f| f.code == codes::TOO_LARGE) => message(
            StatusCode::PAYLOAD_TOO_LARGE,
            "the object is larger than this server accepts",
        ),
        Error::Invalid { fields } if fields.iter().any(|f| f.field == "transfers") => message(
            StatusCode::UNPROCESSABLE_ENTITY,
            "this server speaks the basic transfer only",
        ),
        Error::Invalid { fields } if fields.iter().any(|f| f.field == "hash_algo") => {
            message(StatusCode::CONFLICT, "this server supports sha256 only")
        }
        Error::Invalid { .. } => message(StatusCode::UNPROCESSABLE_ENTITY, "invalid request"),
        Error::NotFound => message(StatusCode::NOT_FOUND, "not found"),
        other => {
            let mut response = auth::error_response(ctx, other);
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(LFS_JSON));
            response
        }
    }
}

fn credentials(headers: &HeaderMap) -> cove_core::git_auth::GitCredentials {
    auth::credentials(headers)
}

pub(crate) async fn authorize(
    ctx: &Ctx,
    headers: &HeaderMap,
    peer: SocketAddr,
    owner: String,
    repo: &str,
    need: cove_core::git_auth::GitNeed,
) -> Result<GitAccess, Response> {
    lfs::access(
        ctx,
        &credentials(headers),
        Some(peer.ip()),
        RepoRef::name(owner, repo_name(repo)),
        need,
    )
    .await
    .map_err(|error| error_response(ctx, &error))
}

/// Reads a JSON body of bounded size.
pub(crate) async fn read_json<T: for<'de> Deserialize<'de>>(body: Body) -> Result<T, Response> {
    let bytes = axum::body::to_bytes(body, MAX_JSON_BYTES)
        .await
        .map_err(|_| message(StatusCode::PAYLOAD_TOO_LARGE, "the request is too large"))?;
    serde_json::from_slice(&bytes).map_err(|_| message(StatusCode::UNPROCESSABLE_ENTITY, "invalid JSON"))
}

#[derive(Deserialize)]
struct BatchBody {
    operation: String,
    #[serde(default)]
    transfers: Vec<String>,
    #[serde(default)]
    hash_algo: Option<String>,
    #[serde(default)]
    objects: Vec<ObjectBody>,
}

#[derive(Deserialize, Serialize)]
struct ObjectBody {
    oid: String,
    size: u64,
}

fn object_url(ctx: &Ctx, access: &GitAccess, tail: &str) -> String {
    format!(
        "{}/{}/{}.git/info/lfs/{tail}",
        ctx.base_url(),
        access.repository.owner.name,
        access.repository.name
    )
}

async fn batch(
    State(ctx): State<Ctx>,
    Path((owner, repo)): Path<(String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let parsed: BatchBody = match read_json(body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let Some(operation) = Operation::parse(&parsed.operation) else {
        return message(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the operation must be download or upload",
        );
    };
    let access = match authorize(&ctx, &headers, peer, owner, &repo, operation.need()).await {
        Ok(access) => access,
        Err(response) => return response,
    };
    let request = BatchRequest {
        operation,
        transfers: parsed.transfers,
        hash_algo: parsed.hash_algo,
        objects: parsed
            .objects
            .into_iter()
            .map(|o| ObjectSpec {
                oid: o.oid,
                size: o.size,
            })
            .collect(),
    };
    let plan = match lfs::batch(&ctx, &access, request).await {
        Ok(plan) => plan,
        Err(error) => return error_response(&ctx, &error),
    };
    // Actions carry a bearer token when somebody is signed in: the transfer then does not depend on the
    // client forwarding its credentials.
    let signed_in = !matches!(access.actor, cove_core::Actor::Anonymous);
    let token = if signed_in
        && plan
            .objects
            .iter()
            .any(|o| matches!(o.action, ObjectAction::Download | ObjectAction::Upload))
    {
        match lfs::issue_token(&ctx, &access, operation) {
            Ok(token) => Some(token),
            Err(error) => return error_response(&ctx, &error),
        }
    } else {
        None
    };
    let action = |href: String| -> Value {
        let mut action = Map::new();
        action.insert("href".into(), Value::String(href));
        if let Some(token) = &token {
            action.insert(
                "header".into(),
                json!({ "Authorization": format!("Bearer {}", token.value) }),
            );
            action.insert("expires_in".into(), json!(token.expires_in));
        }
        Value::Object(action)
    };
    let objects: Vec<Value> = plan
        .objects
        .iter()
        .map(|object| {
            let mut entry = Map::new();
            entry.insert("oid".into(), Value::String(object.oid.clone()));
            entry.insert("size".into(), json!(object.size));
            match &object.action {
                ObjectAction::Download => {
                    entry.insert("authenticated".into(), json!(signed_in));
                    entry.insert(
                        "actions".into(),
                        json!({ "download": action(object_url(&ctx, &access, &format!("objects/{}", object.oid))) }),
                    );
                }
                ObjectAction::Upload => {
                    entry.insert("authenticated".into(), json!(signed_in));
                    entry.insert(
                        "actions".into(),
                        json!({
                            "upload": action(object_url(&ctx, &access, &format!("objects/{}/{}", object.oid, object.size))),
                            "verify": action(object_url(&ctx, &access, "verify")),
                        }),
                    );
                }
                ObjectAction::Present => {}
                ObjectAction::Error { code, message } => {
                    entry.insert("error".into(), json!({ "code": code, "message": message }));
                }
            }
            Value::Object(entry)
        })
        .collect();
    json_response(
        StatusCode::OK,
        &json!({ "transfer": plan.transfer, "objects": objects, "hash_algo": "sha256" }),
    )
}

async fn download(
    State(ctx): State<Ctx>,
    Path((owner, repo, oid)): Path<(String, String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let access = match authorize(
        &ctx,
        &headers,
        peer,
        owner,
        &repo,
        cove_core::git_auth::GitNeed::Fetch,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    // A back end that can hand out pre-signed URLs serves the bytes itself (not for ranges).
    if !headers.contains_key(header::RANGE) {
        match lfs::presigned_download(&ctx, &access, &oid).await {
            Ok(Some(url)) => {
                if let Ok(location) = HeaderValue::from_str(&url) {
                    let mut response = Response::new(Body::empty());
                    *response.status_mut() = StatusCode::FOUND;
                    let headers = response.headers_mut();
                    headers.insert(header::LOCATION, location);
                    headers.insert(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("private, no-store"),
                    );
                    return response;
                }
            }
            Ok(None) => {}
            Err(error) => return error_response(&ctx, &error),
        }
    }
    match lfs::open_object(&ctx, &access, &oid).await {
        Ok(object) => {
            let size = object.size;
            let mut response = Response::new(Body::from_stream(object.into_stream()));
            let headers = response.headers_mut();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            headers.insert(
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            );
            response
        }
        Err(error) => error_response(&ctx, &error),
    }
}

async fn upload(
    State(ctx): State<Ctx>,
    Path((owner, repo, oid, size)): Path<(String, String, String, u64)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let access = match authorize(
        &ctx,
        &headers,
        peer,
        owner,
        &repo,
        cove_core::git_auth::GitNeed::Push,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    let mut upload = match lfs::begin_upload(&ctx, &access, &oid, size).await {
        Ok(upload) => upload,
        Err(error) => return error_response(&ctx, &error),
    };
    let mut stream = body.into_data_stream();
    loop {
        let next =
            std::future::poll_fn(|cx| futures_core::Stream::poll_next(std::pin::Pin::new(&mut stream), cx))
                .await;
        match next {
            Some(Ok(chunk)) => {
                if let Err(error) = upload.write(&chunk).await {
                    return error_response(&ctx, &error);
                }
            }
            Some(Err(_)) => {
                upload.abort().await;
                return message(StatusCode::BAD_REQUEST, "the upload was interrupted");
            }
            None => break,
        }
    }
    match upload.finish().await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(error) => error_response(&ctx, &error),
    }
}

async fn verify(
    State(ctx): State<Ctx>,
    Path((owner, repo)): Path<(String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let access = match authorize(
        &ctx,
        &headers,
        peer,
        owner,
        &repo,
        cove_core::git_auth::GitNeed::Push,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    let object: ObjectBody = match read_json(body).await {
        Ok(object) => object,
        Err(response) => return response,
    };
    match lfs::verify_object(&ctx, &access, &object.oid, object.size).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(Error::NotFound) => message(StatusCode::NOT_FOUND, "object does not exist"),
        Err(error) => error_response(&ctx, &error),
    }
}

fn lock_json(lock: &lfs::Lock) -> Value {
    json!({
        "id": lock.id,
        "path": lock.path,
        "locked_at": lock.locked_at,
        "owner": { "name": lock.owner },
    })
}

#[derive(Deserialize)]
struct RefBody {
    name: String,
}

#[derive(Deserialize)]
struct LockBody {
    path: String,
    #[serde(default, rename = "ref")]
    reference: Option<RefBody>,
}

async fn create_lock(
    State(ctx): State<Ctx>,
    Path((owner, repo)): Path<(String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let access = match authorize(
        &ctx,
        &headers,
        peer,
        owner,
        &repo,
        cove_core::git_auth::GitNeed::Push,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    let parsed: LockBody = match read_json(body).await {
        Ok(parsed) => parsed,
        Err(response) => return response,
    };
    let reference = parsed.reference.as_ref().map(|r| r.name.as_str());
    match lfs::create_lock(&ctx, &access, &parsed.path, reference).await {
        Ok(lfs::LockCreated::Created(lock)) => {
            json_response(StatusCode::CREATED, &json!({ "lock": lock_json(&lock) }))
        }
        Ok(lfs::LockCreated::Exists(lock)) => json_response(
            StatusCode::CONFLICT,
            &json!({ "lock": lock_json(&lock), "message": "already created lock" }),
        ),
        Err(error) => error_response(&ctx, &error),
    }
}

#[derive(Deserialize)]
struct ListQuery {
    path: Option<String>,
    id: Option<String>,
    cursor: Option<String>,
    limit: Option<u32>,
}

impl From<ListQuery> for lfs::LockQuery {
    fn from(query: ListQuery) -> Self {
        lfs::LockQuery {
            path: query.path.filter(|p| !p.is_empty()),
            id: query.id.filter(|p| !p.is_empty()),
            cursor: query.cursor.filter(|p| !p.is_empty()),
            limit: query.limit,
        }
    }
}

async fn list_locks(
    State(ctx): State<Ctx>,
    Path((owner, repo)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let access = match authorize(
        &ctx,
        &headers,
        peer,
        owner,
        &repo,
        cove_core::git_auth::GitNeed::Fetch,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    match lfs::list_locks(&ctx, &access, query.into()).await {
        Ok(page) => {
            let locks: Vec<Value> = page.locks.iter().map(lock_json).collect();
            let mut answer = json!({ "locks": locks });
            if let Some(next) = page.next_cursor {
                answer["next_cursor"] = Value::String(next);
            }
            json_response(StatusCode::OK, &answer)
        }
        Err(error) => error_response(&ctx, &error),
    }
}

#[derive(Deserialize, Default)]
struct VerifyBody {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
}

async fn verify_locks(
    State(ctx): State<Ctx>,
    Path((owner, repo)): Path<(String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let access = match authorize(
        &ctx,
        &headers,
        peer,
        owner,
        &repo,
        cove_core::git_auth::GitNeed::Push,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    let parsed: VerifyBody = read_json(body).await.unwrap_or_default();
    let query = lfs::LockQuery {
        cursor: parsed.cursor.filter(|c| !c.is_empty()),
        limit: parsed.limit,
        ..Default::default()
    };
    match lfs::verify_locks(&ctx, &access, query).await {
        Ok(verified) => {
            let mut answer = json!({
                "ours": verified.ours.iter().map(lock_json).collect::<Vec<_>>(),
                "theirs": verified.theirs.iter().map(lock_json).collect::<Vec<_>>(),
            });
            if let Some(next) = verified.next_cursor {
                answer["next_cursor"] = Value::String(next);
            }
            json_response(StatusCode::OK, &answer)
        }
        Err(error) => error_response(&ctx, &error),
    }
}

#[derive(Deserialize, Default)]
struct UnlockBody {
    #[serde(default)]
    force: bool,
}

async fn unlock(
    State(ctx): State<Ctx>,
    Path((owner, repo, id)): Path<(String, String, String)>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let access = match authorize(
        &ctx,
        &headers,
        peer,
        owner,
        &repo,
        cove_core::git_auth::GitNeed::Push,
    )
    .await
    {
        Ok(access) => access,
        Err(response) => return response,
    };
    let parsed: UnlockBody = read_json(body).await.unwrap_or_default();
    match lfs::unlock(&ctx, &access, &id, parsed.force).await {
        Ok(lock) => json_response(StatusCode::OK, &json!({ "lock": lock_json(&lock) })),
        Err(Error::Forbidden) => message(StatusCode::FORBIDDEN, "the lock is held by somebody else"),
        Err(Error::NotFound) => message(StatusCode::NOT_FOUND, "no such lock"),
        Err(error) => error_response(&ctx, &error),
    }
}
