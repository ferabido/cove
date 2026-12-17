//! File contents: reading (`contents`, `raw`) and writing (`contents` with `POST`, `PUT`, `DELETE`, and the
//! multi-file change).
//!
//! Writes make one commit through `cove_core::code_write::commit_files`, authored by the signed-in user:
//! the `author`, `committer` and `dates` of Gitea's options are not applied (the services decide who
//! commits). `branch` is the branch the change is based on (the default branch when absent); with
//! `new_branch` the commit goes to a new branch started from it.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::Response;
use base64ct::{Base64, Encoding};
use cove_core::code::{
    self, EntryKind, GetCommit, ListCommits, ListDirectory, PathStat, ReadRaw, RevisionKind,
};
use cove_core::code_write::{
    self, CommitFiles, CommitOutcome, CommitResult, ConflictReason, ExpectedFile, FileData, FileOp,
    PathConflict,
};
use cove_core::repos::{self, RepoRef};
use cove_core::{Actor, Error, PageRequest};
use futures_util::StreamExt;
use http::{HeaderValue, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

use super::git_data::commit_meta;
use super::json_status;
use super::misc::MAX_BLOB_BYTES;
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, commit_time};
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

/// The most entries of a directory `contents` lists.
const MAX_DIR_ENTRIES: usize = 1000;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/contents", get_root);
    routes.post("/repos/{owner}/{repo}/contents", change_files);
    routes.get("/repos/{owner}/{repo}/contents/{filepath}", get_contents);
    routes.post("/repos/{owner}/{repo}/contents/{filepath}", create_file);
    routes.put("/repos/{owner}/{repo}/contents/{filepath}", update_file);
    routes.delete("/repos/{owner}/{repo}/contents/{filepath}", delete_file);
    routes.get("/repos/{owner}/{repo}/raw/{filepath}", raw);
    // The server resolves LFS pointers in `raw` already, so `media` is the same answer.
    routes.get("/repos/{owner}/{repo}/media/{filepath}", raw);
    routes.get("/repos/{owner}/{repo}/file-contents", get_files);
    routes.post("/repos/{owner}/{repo}/file-contents", post_files);
}

/// The most files one `file-contents` request asks for.
const MAX_FILES: usize = 100;

#[derive(Deserialize, Default)]
#[serde(default)]
struct GetFilesOptions {
    files: Vec<String>,
}

async fn files_of(
    api: &Api,
    actor: &Actor,
    owner: &str,
    repo: &str,
    rev: Option<&str>,
    options: GetFilesOptions,
) -> ApiResult {
    if options.files.len() > MAX_FILES {
        return Err(ApiError::invalid("files", "too_many"));
    }
    let mut out = Vec::new();
    for path in &options.files {
        match contents_value(api, actor, owner, repo, path, rev).await {
            Ok(Value::Array(_)) => {}
            Ok(value) => out.push(value),
            Err(error) => return Err(error),
        }
    }
    Ok(super::json(&out))
}

/// `GET /repos/{owner}/{repo}/file-contents?body={"files":[...]}`: the metadata and content of several files.
async fn get_files(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    params: Params,
) -> ApiResult {
    let options: GetFilesOptions = match params.get("body") {
        Some(text) => json_body(text.as_bytes())?,
        None => GetFilesOptions::default(),
    };
    files_of(&api, &actor, &owner, &repo, params.get("ref"), options).await
}

/// `POST /repos/{owner}/{repo}/file-contents`: the same with the list in the body.
async fn post_files(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    params: Params,
    body: bytes::Bytes,
) -> ApiResult {
    let options: GetFilesOptions = json_body(&body)?;
    files_of(&api, &actor, &owner, &repo, params.get("ref"), options).await
}

/// How a revision is named in links: `src/branch/main`, `src/tag/v1`, `src/commit/<sha>`.
struct Anchor {
    kind: &'static str,
    name: String,
}

impl Anchor {
    fn of(revision: &code::ResolvedRevision) -> Self {
        match revision.kind {
            RevisionKind::Branch | RevisionKind::Head => Anchor {
                kind: "branch",
                name: revision
                    .ref_name
                    .as_deref()
                    .and_then(|name| name.strip_prefix("refs/heads/"))
                    .unwrap_or(&revision.name)
                    .to_owned(),
            },
            RevisionKind::Tag => Anchor {
                kind: "tag",
                name: revision.name.clone(),
            },
            _ => Anchor {
                kind: "commit",
                name: revision.commit.clone(),
            },
        }
    }
}

/// What `ContentsResponse` shows of an entry.
struct Entry<'a> {
    path: &'a str,
    kind: EntryKind,
    id: &'a str,
    size: u64,
    target: Option<&'a str>,
    last_commit: Option<(&'a str, Option<i64>)>,
    content: Option<String>,
}

/// Gitea's `ContentsResponse`.
fn contents_json(urls: &Urls, repo_path: &str, anchor: &Anchor, entry: &Entry<'_>) -> Value {
    let name = entry.path.rsplit('/').next().unwrap_or(entry.path);
    let (kind, is_dir) = match entry.kind {
        EntryKind::File | EntryKind::Executable => ("file", false),
        EntryKind::Directory => ("dir", true),
        EntryKind::Symlink => ("symlink", false),
        EntryKind::Submodule => ("submodule", false),
    };
    let api_url = urls.api(&format!(
        "/repos/{repo_path}/contents/{}?ref={}",
        entry.path, anchor.name
    ));
    let html_url = urls.html(&format!(
        "/{repo_path}/src/{}/{}/{}",
        anchor.kind, anchor.name, entry.path
    ));
    let git_url = match entry.kind {
        EntryKind::Directory => urls.api(&format!("/repos/{repo_path}/git/trees/{}", entry.id)),
        _ => urls.api(&format!("/repos/{repo_path}/git/blobs/{}", entry.id)),
    };
    let download_url = if is_dir || entry.kind == EntryKind::Submodule {
        Value::Null
    } else {
        json!(urls.html(&format!(
            "/{repo_path}/raw/{}/{}/{}",
            anchor.kind, anchor.name, entry.path
        )))
    };
    let mut out = json!({
        "name": name,
        "path": entry.path,
        "sha": entry.id,
        "type": kind,
        "size": entry.size,
        "encoding": entry.content.as_ref().map(|_| "base64"),
        "content": entry.content,
        "url": api_url,
        "html_url": html_url,
        "git_url": git_url,
        "download_url": download_url,
        "_links": {"self": api_url, "git": git_url, "html": html_url},
    });
    if let Some(target) = entry.target {
        out["target"] = json!(target);
    }
    if let Some((sha, time)) = entry.last_commit {
        out["last_commit_sha"] = json!(sha);
        if let Some(time) = time {
            let when = commit_time(Some(time), 0);
            out["last_author_date"] = json!(when);
            out["last_committer_date"] = json!(when);
        }
    }
    out
}

/// The bytes of a blob, when it is small enough to return inline.
async fn read_inline(api: &Api, actor: &Actor, repo: &RepoRef, rev: &str, path: &str) -> ApiResult<Vec<u8>> {
    let file = code::read_raw(
        &api.ctx,
        actor,
        ReadRaw {
            repo: repo.clone(),
            rev: Some(rev.to_owned()),
            path: path.to_owned(),
            offset: None,
            length: None,
        },
    )
    .await?;
    let mut bytes = Vec::with_capacity(usize::try_from(file.length).unwrap_or(0));
    let mut stream = file.stream;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            tracing::warn!(%error, "cannot read a file for the API");
            ApiError::new(StatusCode::SERVICE_UNAVAILABLE, "busy, try again")
        })?;
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn not_found_on_invalid(error: Error) -> ApiError {
    match error {
        Error::Invalid { .. } => ApiError::not_found(),
        other => other.into(),
    }
}

/// The contents of `path` at `rev`: an object for a file, a link or a submodule, an array for a directory.
async fn contents(
    api: &Api,
    actor: &Actor,
    owner: &str,
    repo: &str,
    path: &str,
    rev: Option<&str>,
) -> ApiResult {
    Ok(super::json(
        &contents_value(api, actor, owner, repo, path, rev).await?,
    ))
}

async fn contents_value(
    api: &Api,
    actor: &Actor,
    owner: &str,
    repo: &str,
    path: &str,
    rev: Option<&str>,
) -> ApiResult<Value> {
    let target = repo_ref(owner.to_owned(), repo.to_owned());
    let urls = Urls::new(api);
    let repo_path = format!("{owner}/{repo}");
    let stat = code::stat_path(&api.ctx, actor, target.clone(), rev, path)
        .await
        .map_err(not_found_on_invalid)?;
    let anchor = Anchor::of(&stat.revision);
    if stat.kind == EntryKind::Directory {
        let mut out = Vec::new();
        let mut cursor = None;
        loop {
            let dir = code::list_directory(
                &api.ctx,
                actor,
                ListDirectory {
                    repo: target.clone(),
                    rev: Some(stat.revision.commit.clone()),
                    path: stat.path.clone(),
                    last_commits: true,
                    page: PageRequest {
                        cursor: cursor.take(),
                        limit: Some(PageRequest::MAX_LIMIT),
                    },
                },
            )
            .await
            .map_err(not_found_on_invalid)?;
            for entry in &dir.entries.items {
                out.push(contents_json(
                    &urls,
                    &repo_path,
                    &anchor,
                    &Entry {
                        path: &entry.path,
                        kind: entry.kind,
                        id: &entry.id,
                        size: entry.size.unwrap_or(0),
                        target: None,
                        last_commit: entry.last_commit.as_ref().map(|c| (c.id.as_str(), c.time)),
                        content: None,
                    },
                ));
            }
            match dir.entries.next_cursor {
                Some(next) if out.len() < MAX_DIR_ENTRIES => cursor = Some(next),
                _ => break,
            }
        }
        return Ok(Value::Array(out));
    }
    let content = if stat.kind != EntryKind::Symlink
        && stat.kind != EntryKind::Submodule
        && i64::try_from(stat.size).is_ok_and(|size| size <= MAX_BLOB_BYTES)
    {
        let bytes = read_inline(api, actor, &target, &stat.revision.commit, &stat.path).await?;
        Some(Base64::encode_string(&bytes))
    } else {
        None
    };
    let last = last_commit_of(api, actor, &target, &stat).await;
    let entry = Entry {
        path: &stat.path,
        kind: stat.kind,
        id: &stat.id,
        size: stat.size,
        target: stat.symlink_target.as_deref(),
        last_commit: last.as_ref().map(|(id, time)| (id.as_str(), *time)),
        content,
    };
    Ok(contents_json(&urls, &repo_path, &anchor, &entry))
}

/// The last commit that changed the path, when it can be found.
async fn last_commit_of(
    api: &Api,
    actor: &Actor,
    target: &RepoRef,
    stat: &PathStat,
) -> Option<(String, Option<i64>)> {
    let mut input = ListCommits::new(target.clone(), Some(stat.revision.commit.clone()));
    input.path = Some(stat.path.clone());
    input.page = cove_core::PageRequest::first().with_limit(1);
    let list = code::list_commits(&api.ctx, actor, input).await.ok()?;
    let first = list.commits.items.into_iter().next()?;
    Some((first.id, first.committer.time))
}

/// `GET /repos/{owner}/{repo}/contents`: the root directory.
async fn get_root(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    params: Params,
) -> ApiResult {
    contents(&api, &actor, &owner, &repo, "", params.get("ref")).await
}

/// `GET /repos/{owner}/{repo}/contents/{filepath}`.
async fn get_contents(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, filepath)): Path<(String, String, String)>,
    params: Params,
) -> ApiResult {
    contents(&api, &actor, &owner, &repo, &filepath, params.get("ref")).await
}

/// `GET /repos/{owner}/{repo}/raw/{filepath}`: the bytes of a file. The type is `text/plain; charset=utf-8`
/// for what looks like text (no NUL byte at the start) and `application/octet-stream` otherwise; the
/// content security policy of the server keeps either from running.
async fn raw(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, filepath)): Path<(String, String, String)>,
    params: Params,
) -> ApiResult {
    let file = code::read_raw(
        &api.ctx,
        &actor,
        ReadRaw {
            repo: repo_ref(owner, repo),
            rev: params.get("ref").map(str::to_owned),
            path: filepath,
            offset: None,
            length: None,
        },
    )
    .await
    .map_err(not_found_on_invalid)?;
    let mut stream = file.stream;
    let first = stream.next().await;
    let text = match &first {
        Some(Ok(chunk)) => !chunk.contains(&0),
        _ => true,
    };
    let body = Body::from_stream(futures_util::stream::iter(first).chain(stream));
    let mut response = Response::new(body);
    let kind = if text {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    };
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(file.length));
    Ok(response)
}

// ---- writing ----

#[derive(Deserialize, Default)]
#[serde(default)]
struct FileOptions {
    content: String,
    message: String,
    branch: String,
    new_branch: String,
    sha: String,
    from_path: String,
    signoff: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChangeFileOperation {
    operation: String,
    path: String,
    content: String,
    from_path: String,
    sha: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ChangeFilesOptions {
    files: Vec<ChangeFileOperation>,
    message: String,
    branch: String,
    new_branch: String,
    signoff: bool,
}

/// The error of the first path that did not fit, with Gitea's status.
fn conflict_error(conflicts: &[PathConflict]) -> ApiError {
    let Some(first) = conflicts.first() else {
        return ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the change does not fit the repository",
        );
    };
    match first.reason {
        ConflictReason::AlreadyExists => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("repository file already exists [path: {}]", first.path),
        ),
        ConflictReason::Changed => ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "sha does not match [path: {}, current: {}]",
                first.path,
                first.actual_blob.as_deref().unwrap_or("none")
            ),
        ),
        ConflictReason::NotFound => ApiError::new(
            StatusCode::NOT_FOUND,
            format!("repository file does not exist [path: {}]", first.path),
        ),
        ConflictReason::InvalidPath | ConflictReason::Duplicate => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("invalid path [path: {}]", first.path),
        ),
        ConflictReason::NotAFile | ConflictReason::ParentNotADirectory => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("a path is in the way [path: {}]", first.path),
        ),
    }
}

/// Makes the commit of a write request and returns it with the resolved repository.
async fn commit(
    api: &Api,
    actor: &Actor,
    (owner, repo): (&str, &str),
    files: Vec<FileOp>,
    message: String,
    options: (&str, &str, bool),
) -> Result<CommitResult, ApiError> {
    let (branch, new_branch, signoff) = options;
    let target = repo_ref(owner.to_owned(), repo.to_owned());
    let repository = repos::get_repository(&api.ctx, actor, target.clone()).await?;
    let base = if branch.is_empty() {
        repository.default_branch.clone()
    } else {
        branch.to_owned()
    };
    // A repository without commits takes the first commit on the branch asked for.
    let (on, create, start) = match (new_branch.is_empty(), repository.empty) {
        (true, _) => (base, false, None),
        (false, true) => (new_branch.to_owned(), false, None),
        (false, false) => (new_branch.to_owned(), true, Some(base)),
    };
    let outcome = code_write::commit_files(
        &api.ctx,
        actor,
        CommitFiles {
            repo: RepoRef::Id(repository.id),
            branch: on,
            create_branch: create,
            start,
            expected_tip: None,
            files,
            message,
            signoff,
            allow_empty: false,
        },
    )
    .await?;
    match outcome {
        CommitOutcome::Committed(done) => Ok(done),
        CommitOutcome::Conflicts(conflicts) => Err(conflict_error(&conflicts)),
        // `CommitOutcome` is non-exhaustive in spirit; a new outcome is a fault here.
        #[allow(unreachable_patterns)]
        _ => Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")),
    }
}

/// Gitea's `FileCommitResponse` of a made commit.
pub(crate) async fn commit_response(
    api: &Api,
    actor: &Actor,
    repo_path: &str,
    done: &CommitResult,
) -> ApiResult<Value> {
    let urls = Urls::new(api);
    let details = code::get_commit(
        &api.ctx,
        actor,
        GetCommit {
            repo: RepoRef::Id(
                repos::get_repository(&api.ctx, actor, repo_ref_of(repo_path))
                    .await?
                    .id,
            ),
            rev: Some(done.commit.clone()),
            containing: false,
        },
    )
    .await?;
    let commit = details.commit;
    let person = |p: &code::Person| json!({"name": p.name, "email": p.email, "date": commit_time(p.time, p.offset_minutes)});
    Ok(json!({
        "url": urls.api(&format!("/repos/{repo_path}/git/commits/{}", commit.id)),
        "sha": commit.id,
        "html_url": urls.html(&format!("/{repo_path}/commit/{}", commit.id)),
        "author": person(&commit.author),
        "committer": person(&commit.committer),
        "parents": commit.parents.iter().map(|p| commit_meta(&urls, repo_path, p)).collect::<Vec<_>>(),
        "message": commit.message.clone().unwrap_or_else(|| commit.summary.clone()),
        "tree": {
            "url": urls.api(&format!("/repos/{repo_path}/git/trees/{}", commit.tree)),
            "sha": commit.tree,
        },
        "created": commit_time(commit.committer.time, commit.committer.offset_minutes),
    }))
}

fn repo_ref_of(repo_path: &str) -> RepoRef {
    let (owner, name) = repo_path.split_once('/').unwrap_or((repo_path, ""));
    repo_ref(owner.to_owned(), name.to_owned())
}

/// Gitea's `ContentsResponse` of a file the commit wrote (without its content).
async fn written(
    api: &Api,
    actor: &Actor,
    repo_path: &str,
    done: &CommitResult,
    path: &str,
) -> ApiResult<Value> {
    let stat = code::stat_path(&api.ctx, actor, repo_ref_of(repo_path), Some(&done.commit), path).await?;
    let urls = Urls::new(api);
    let anchor = Anchor {
        kind: "branch",
        name: done.branch.clone(),
    };
    Ok(contents_json(
        &urls,
        repo_path,
        &anchor,
        &Entry {
            path: &stat.path,
            kind: stat.kind,
            id: &stat.id,
            size: stat.size,
            target: stat.symlink_target.as_deref(),
            last_commit: Some((&done.commit, None)),
            content: None,
        },
    ))
}

fn require(field: &str, value: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        Err(ApiError::invalid(field, "required"))
    } else {
        Ok(())
    }
}

/// `POST /repos/{owner}/{repo}/contents/{filepath}`: creates a file; one that exists is a `422`.
async fn create_file(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, filepath)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: FileOptions = json_body(&body)?;
    let message = default_message(&input.message, || format!("Add '{filepath}'"));
    let op = FileOp::Write {
        path: filepath.clone(),
        content: FileData::Base64(input.content),
        mode: None,
        expect: ExpectedFile::Absent,
    };
    let done = commit(
        &api,
        &actor,
        (&owner, &repo),
        vec![op],
        message,
        (&input.branch, &input.new_branch, input.signoff),
    )
    .await?;
    let repo_path = format!("{owner}/{repo}");
    let content = written(&api, &actor, &repo_path, &done, &filepath).await?;
    let commit = commit_response(&api, &actor, &repo_path, &done).await?;
    Ok(json_status(
        StatusCode::CREATED,
        &json!({"content": content, "commit": commit}),
    ))
}

/// `PUT /repos/{owner}/{repo}/contents/{filepath}`: updates a file whose blob is `sha`, optionally moving it
/// from `from_path`.
async fn update_file(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, filepath)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: FileOptions = json_body(&body)?;
    require("sha", &input.sha)?;
    let message = default_message(&input.message, || format!("Update '{filepath}'"));
    let op = if input.from_path.is_empty() {
        FileOp::Write {
            path: filepath.clone(),
            content: FileData::Base64(input.content),
            mode: None,
            expect: ExpectedFile::Blob(input.sha),
        }
    } else {
        FileOp::Move {
            from: input.from_path,
            to: filepath.clone(),
            content: Some(FileData::Base64(input.content)),
            mode: None,
            expect: ExpectedFile::Blob(input.sha),
        }
    };
    let done = commit(
        &api,
        &actor,
        (&owner, &repo),
        vec![op],
        message,
        (&input.branch, &input.new_branch, input.signoff),
    )
    .await?;
    let repo_path = format!("{owner}/{repo}");
    let content = written(&api, &actor, &repo_path, &done, &filepath).await?;
    let commit = commit_response(&api, &actor, &repo_path, &done).await?;
    Ok(json_status(
        StatusCode::OK,
        &json!({"content": content, "commit": commit}),
    ))
}

/// `DELETE /repos/{owner}/{repo}/contents/{filepath}`: deletes a file whose blob is `sha`.
async fn delete_file(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, filepath)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: FileOptions = json_body(&body)?;
    require("sha", &input.sha)?;
    let message = default_message(&input.message, || format!("Delete '{filepath}'"));
    let op = FileOp::Delete {
        path: filepath,
        expect: ExpectedFile::Blob(input.sha),
    };
    let done = commit(
        &api,
        &actor,
        (&owner, &repo),
        vec![op],
        message,
        (&input.branch, &input.new_branch, input.signoff),
    )
    .await?;
    let commit = commit_response(&api, &actor, &format!("{owner}/{repo}"), &done).await?;
    Ok(json_status(
        StatusCode::OK,
        &json!({"content": null, "commit": commit}),
    ))
}

fn default_message(given: &str, otherwise: impl FnOnce() -> String) -> String {
    if given.trim().is_empty() {
        otherwise()
    } else {
        given.to_owned()
    }
}

/// `POST /repos/{owner}/{repo}/contents`: several changes in one commit (`create`, `update`, `upload` (create
/// or replace), `rename`, `delete`).
async fn change_files(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: ChangeFilesOptions = json_body(&body)?;
    if input.files.is_empty() {
        return Err(ApiError::invalid("files", "required"));
    }
    let mut ops = Vec::new();
    let mut paths = Vec::new();
    for (n, file) in input.files.into_iter().enumerate() {
        require(&format!("files[{n}].path"), &file.path)?;
        let path = file.path.clone();
        let expect = |sha: &str| {
            if sha.is_empty() {
                ExpectedFile::Any
            } else {
                ExpectedFile::Blob(sha.to_owned())
            }
        };
        match file.operation.as_str() {
            "create" | "" => ops.push(FileOp::Write {
                path: file.path,
                content: FileData::Base64(file.content),
                mode: None,
                expect: ExpectedFile::Absent,
            }),
            "update" => {
                require(&format!("files[{n}].sha"), &file.sha)?;
                ops.push(FileOp::Write {
                    path: file.path,
                    content: FileData::Base64(file.content),
                    mode: None,
                    expect: expect(&file.sha),
                });
            }
            "upload" => ops.push(FileOp::Write {
                path: file.path,
                content: FileData::Base64(file.content),
                mode: None,
                expect: ExpectedFile::Any,
            }),
            "rename" => {
                require(&format!("files[{n}].from_path"), &file.from_path)?;
                ops.push(FileOp::Move {
                    from: file.from_path,
                    to: file.path,
                    content: Some(file.content).filter(|c| !c.is_empty()).map(FileData::Base64),
                    mode: None,
                    expect: expect(&file.sha),
                });
            }
            "delete" => {
                require(&format!("files[{n}].sha"), &file.sha)?;
                ops.push(FileOp::Delete {
                    path: file.path,
                    expect: expect(&file.sha),
                });
                continue;
            }
            _ => return Err(ApiError::invalid(&format!("files[{n}].operation"), "invalid")),
        }
        paths.push(path);
    }
    let message = default_message(&input.message, || "Apply changes".to_owned());
    let done = commit(
        &api,
        &actor,
        (&owner, &repo),
        ops,
        message,
        (&input.branch, &input.new_branch, input.signoff),
    )
    .await?;
    let repo_path = format!("{owner}/{repo}");
    let mut files = Vec::new();
    for path in &paths {
        files.push(written(&api, &actor, &repo_path, &done, path).await?);
    }
    let commit = commit_response(&api, &actor, &repo_path, &done).await?;
    Ok(json_status(
        StatusCode::CREATED,
        &json!({"files": files, "commit": commit}),
    ))
}
