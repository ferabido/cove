//! Releases, their assets, archives and the files of issues and comments (E09.11), in Gitea's shapes.
//!
//! The rules are in `cove_core::releases`, `cove_core::attachments` and `cove_core::archives`. Deviations
//! from Gitea: a release asset can be uploaded by the multipart field `attachment` only (no `external_url`);
//! `target_commitish` of a release shows the branch or commit a new tag was made at (the default branch
//! when none was given); a draft gets its tag when it is published.

use axum::body::Body;
use axum::extract::{Multipart, Path, State};
use cove_core::archives::{self, ArchiveFormat, GetArchive};
use cove_core::attachments::{self, Attachment};
use cove_core::issues::{self, AttachmentTarget, IssueRef};
use cove_core::releases::{
    self, CreateRelease, DeleteRelease, Drafts, ListReleases, Release, ReleaseSelector, UpdateRelease,
};
use cove_core::{AttachmentId, CommentId, ReleaseId};
use http::{HeaderValue, header};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, time, time_opt};
use crate::paging::PageCx;
use crate::params::{Params, json_body};
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/releases", list_releases);
    routes.post("/repos/{owner}/{repo}/releases", create_release);
    routes.get("/repos/{owner}/{repo}/releases/latest", latest_release);
    routes.get("/repos/{owner}/{repo}/releases/tags/{tag}", release_by_tag);
    routes.delete("/repos/{owner}/{repo}/releases/tags/{tag}", delete_release_by_tag);
    routes.get("/repos/{owner}/{repo}/releases/{id}", get_release);
    routes.patch("/repos/{owner}/{repo}/releases/{id}", edit_release);
    routes.delete("/repos/{owner}/{repo}/releases/{id}", delete_release);
    routes.get("/repos/{owner}/{repo}/releases/{id}/assets", list_release_assets);
    routes.post("/repos/{owner}/{repo}/releases/{id}/assets", upload_release_asset);
    routes.get(
        "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
        get_release_asset,
    );
    routes.patch(
        "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
        edit_release_asset,
    );
    routes.delete(
        "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
        delete_release_asset,
    );
    routes.get("/repos/{owner}/{repo}/archive/{archive}", get_archive);
    routes.get("/repos/{owner}/{repo}/issues/{index}/assets", list_issue_assets);
    routes.post("/repos/{owner}/{repo}/issues/{index}/assets", upload_issue_asset);
    routes.get(
        "/repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}",
        get_issue_asset,
    );
    routes.patch(
        "/repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}",
        edit_issue_asset,
    );
    routes.delete(
        "/repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}",
        delete_issue_asset,
    );
    routes.get(
        "/repos/{owner}/{repo}/issues/comments/{id}/assets",
        list_comment_assets,
    );
    routes.post(
        "/repos/{owner}/{repo}/issues/comments/{id}/assets",
        upload_comment_asset,
    );
    routes.get(
        "/repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}",
        get_comment_asset,
    );
    routes.patch(
        "/repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}",
        edit_comment_asset,
    );
    routes.delete(
        "/repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}",
        delete_comment_asset,
    );
}

fn full_name(owner: &str, repo: &str) -> String {
    format!("{owner}/{repo}")
}

/// Gitea's `Attachment`. A release file is downloaded from the release's path, any other from its uuid.
fn attachment_json(urls: &Urls, path: &str, tag: Option<&str>, a: &Attachment) -> Value {
    let download = match tag {
        Some(tag) => urls.html(&format!("/{path}/releases/download/{tag}/{}", a.name)),
        None => urls.html(&a.path()),
    };
    json!({
        "id": a.id.get(),
        "name": a.name,
        "size": a.size,
        "download_count": a.download_count,
        "created_at": time(a.created_at),
        "uuid": a.uuid,
        "browser_download_url": download,
    })
}

/// Gitea's `Release`.
fn release_json(urls: &Urls, path: &str, release: &Release) -> Value {
    let id = release.id.get();
    let api = urls.api(&format!("/repos/{path}/releases/{id}"));
    json!({
        "id": id,
        "tag_name": release.tag_name,
        "target_commitish": release.target,
        "name": release.title,
        "body": release.body,
        "url": api,
        "html_url": urls.html(&release.page_path(path)),
        "tarball_url": urls.html(&release.tarball_path(path)),
        "zipball_url": urls.html(&release.zipball_path(path)),
        "upload_url": format!("{api}/assets"),
        "draft": release.draft,
        "prerelease": release.prerelease,
        "created_at": time(release.created_at),
        "published_at": time_opt(release.published_at),
        "author": release.author.as_ref().map(|a| GUser::basic(urls, a.id, &a.name)),
        "assets": release
            .assets
            .iter()
            .map(|a| attachment_json(urls, path, Some(&release.tag_name), a))
            .collect::<Vec<_>>(),
    })
}

/// `GET /repos/{owner}/{repo}/releases`: `draft` and `pre-release` filter; drafts only for writers.
async fn list_releases(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let urls = Urls::new(&api);
    let path = full_name(&owner, &repo);
    let drafts = match params.flag("draft")? {
        Some(true) => Drafts::Only,
        Some(false) => Drafts::Hide,
        None => Drafts::Include,
    };
    let prerelease = params.flag("pre-release")?;
    let listed = cx
        .collect(|page| {
            releases::list_releases(
                &api.ctx,
                &actor,
                ListReleases {
                    repo: target.clone(),
                    drafts,
                    prerelease,
                    page,
                },
            )
        })
        .await?;
    cx.respond(listed.map(|r| release_json(&urls, &path, &r)))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct CreateReleaseOption {
    tag_name: String,
    target_commitish: String,
    name: String,
    body: String,
    draft: bool,
    prerelease: bool,
}

/// `POST /repos/{owner}/{repo}/releases`.
async fn create_release(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: CreateReleaseOption = json_body(&body)?;
    let made = releases::create_release(
        &api.ctx,
        &actor,
        CreateRelease {
            repo: repo_ref(owner.clone(), repo.clone()),
            tag_name: input.tag_name,
            target: Some(input.target_commitish).filter(|t| !t.is_empty()),
            title: Some(input.name).filter(|t| !t.is_empty()),
            body: Some(input.body),
            draft: input.draft,
            prerelease: input.prerelease,
        },
    )
    .await
    .map_err(|e| match e {
        cove_core::Error::Conflict { code } if code == cove_core::codes::RELEASE_EXISTS => {
            ApiError::new(http::StatusCode::CONFLICT, "release already exists for this tag")
        }
        other => other.into(),
    })?;
    Ok(created(&release_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        &made,
    )))
}

async fn one(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
    which: ReleaseSelector,
) -> ApiResult {
    let found = releases::get_release(
        &api.ctx,
        actor,
        repo_ref(owner.to_owned(), repo.to_owned()),
        which,
    )
    .await?;
    Ok(json(&release_json(
        &Urls::new(api),
        &full_name(owner, repo),
        &found,
    )))
}

fn release_id(id: i64) -> ReleaseId {
    ReleaseId::new(id)
}

/// `GET /repos/{owner}/{repo}/releases/latest`.
async fn latest_release(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
) -> ApiResult {
    one(&api, &actor, &owner, &repo, ReleaseSelector::Latest).await
}

/// `GET /repos/{owner}/{repo}/releases/tags/{tag}`.
async fn release_by_tag(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, tag)): Path<(String, String, String)>,
) -> ApiResult {
    one(&api, &actor, &owner, &repo, ReleaseSelector::Tag(tag)).await
}

/// `GET /repos/{owner}/{repo}/releases/{id}`.
async fn get_release(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, i64)>,
) -> ApiResult {
    one(&api, &actor, &owner, &repo, ReleaseSelector::Id(release_id(id))).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditReleaseOption {
    tag_name: Option<String>,
    target_commitish: Option<String>,
    name: Option<String>,
    body: Option<String>,
    draft: Option<bool>,
    prerelease: Option<bool>,
}

/// `PATCH /repos/{owner}/{repo}/releases/{id}`.
async fn edit_release(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, i64)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditReleaseOption = json_body(&body)?;
    let made = releases::update_release(
        &api.ctx,
        &actor,
        UpdateRelease {
            repo: repo_ref(owner.clone(), repo.clone()),
            release: release_id(id),
            tag_name: input.tag_name,
            target: input.target_commitish.filter(|t| !t.is_empty()),
            title: input.name,
            body: input.body,
            draft: input.draft,
            prerelease: input.prerelease,
        },
    )
    .await?;
    Ok(json(&release_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        &made,
    )))
}

/// `DELETE /repos/{owner}/{repo}/releases/{id}`: the tag stays.
async fn delete_release(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, i64)>,
) -> ApiResult {
    releases::delete_release(
        &api.ctx,
        &actor,
        DeleteRelease {
            repo: repo_ref(owner, repo),
            release: release_id(id),
            delete_tag: false,
        },
    )
    .await?;
    Ok(no_content())
}

/// `DELETE /repos/{owner}/{repo}/releases/tags/{tag}`: the release goes, and so does the tag (as in Gitea).
async fn delete_release_by_tag(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, tag)): Path<(String, String, String)>,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    let found = releases::get_release(&api.ctx, &actor, target.clone(), ReleaseSelector::Tag(tag)).await?;
    releases::delete_release(
        &api.ctx,
        &actor,
        DeleteRelease {
            repo: target,
            release: found.id,
            delete_tag: true,
        },
    )
    .await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Assets

fn attachment_id(id: i64) -> AttachmentId {
    AttachmentId::new(id)
}

/// `GET /repos/{owner}/{repo}/releases/{id}/assets`.
async fn list_release_assets(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, i64)>,
) -> ApiResult {
    let found = releases::get_release(
        &api.ctx,
        &actor,
        repo_ref(owner.clone(), repo.clone()),
        ReleaseSelector::Id(release_id(id)),
    )
    .await?;
    let urls = Urls::new(&api);
    let path = full_name(&owner, &repo);
    let items: Vec<Value> = found
        .assets
        .iter()
        .map(|a| attachment_json(&urls, &path, Some(&found.tag_name), a))
        .collect();
    Ok(json(&items))
}

/// The multipart field `attachment` of an upload and the name of the file: the query `name`, else the
/// file name of the field.
async fn next_file<'a>(
    multipart: &'a mut Multipart,
    name: Option<&str>,
) -> Result<(axum::extract::multipart::Field<'a>, String, Option<String>), ApiError> {
    let field = match multipart.next_field().await {
        Ok(Some(field)) if field.name() == Some("attachment") => field,
        Ok(_) => {
            return Err(ApiError::bad_request(
                "the first multipart field must be `attachment`",
            ));
        }
        Err(_) => return Err(ApiError::bad_request("the multipart body is malformed")),
    };
    let file_name = field.file_name().map(str::to_owned);
    let content_type = field.content_type().map(str::to_owned);
    let name = name
        .map(str::to_owned)
        .or(file_name)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ApiError::bad_request("the file has no name"))?;
    Ok((field, name, content_type))
}

/// A file over the limit is `413`, every other error as usual.
fn too_large(error: cove_core::Error) -> ApiError {
    match &error {
        cove_core::Error::Invalid { fields } if fields.iter().any(|f| f.field == "file") => {
            ApiError::new(http::StatusCode::PAYLOAD_TOO_LARGE, "the file is too large")
        }
        _ => error.into(),
    }
}

fn malformed(_: axum::extract::multipart::MultipartError) -> ApiError {
    ApiError::bad_request("the multipart body is malformed")
}

/// `POST /repos/{owner}/{repo}/releases/{id}/assets`: multipart field `attachment`, query `name`.
async fn upload_release_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): Path<(String, String, i64)>,
    params: Params,
    multipart: Multipart,
) -> ApiResult {
    let mut multipart = multipart;
    let target = repo_ref(owner.clone(), repo.clone());
    let found = releases::get_release(
        &api.ctx,
        &actor,
        target.clone(),
        ReleaseSelector::Id(release_id(id)),
    )
    .await?;
    let (mut field, name, content_type) = next_file(&mut multipart, params.get("name")).await?;
    let mut upload =
        releases::begin_release_asset(&api.ctx, &actor, target, release_id(id), &name, content_type).await?;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                if let Err(error) = upload.write(&chunk).await {
                    upload.abort().await;
                    return Err(too_large(error));
                }
            }
            Ok(None) => break,
            Err(error) => {
                upload.abort().await;
                return Err(malformed(error));
            }
        }
    }
    let asset = upload.finish().await?;
    Ok(created(&attachment_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        Some(&found.tag_name),
        &asset,
    )))
}

/// `GET /repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}`.
async fn get_release_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id, asset)): Path<(String, String, i64, i64)>,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let found = releases::get_release(
        &api.ctx,
        &actor,
        target.clone(),
        ReleaseSelector::Id(release_id(id)),
    )
    .await?;
    let one =
        releases::get_release_asset(&api.ctx, &actor, target, release_id(id), attachment_id(asset)).await?;
    Ok(json(&attachment_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        Some(&found.tag_name),
        &one,
    )))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EditAttachmentOptions {
    name: String,
}

/// `PATCH /repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}`: rename.
async fn edit_release_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id, asset)): Path<(String, String, i64, i64)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: EditAttachmentOptions = json_body(&body)?;
    let target = repo_ref(owner.clone(), repo.clone());
    let found = releases::get_release(
        &api.ctx,
        &actor,
        target.clone(),
        ReleaseSelector::Id(release_id(id)),
    )
    .await?;
    let one = releases::rename_release_asset(
        &api.ctx,
        &actor,
        target,
        release_id(id),
        attachment_id(asset),
        &input.name,
    )
    .await?;
    Ok(created(&attachment_json(
        &Urls::new(&api),
        &full_name(&owner, &repo),
        Some(&found.tag_name),
        &one,
    )))
}

/// `DELETE /repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}`.
async fn delete_release_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id, asset)): Path<(String, String, i64, i64)>,
) -> ApiResult {
    releases::delete_release_asset(
        &api.ctx,
        &actor,
        repo_ref(owner, repo),
        release_id(id),
        attachment_id(asset),
    )
    .await?;
    Ok(no_content())
}

// ---------------------------------------------------------------------------------------------------
// Archive

/// `GET /repos/{owner}/{repo}/archive/{archive}`: `{ref}.zip`, `.tar.gz` or `.tar`.
async fn get_archive(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, archive)): Path<(String, String, String)>,
) -> ApiResult {
    let (revision, format) = ArchiveFormat::split_name(&archive)
        .filter(|(revision, _)| !revision.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request("the archive must be named {ref}.zip, {ref}.tar.gz or {ref}.tar")
        })?;
    let download = archives::open_archive(
        &api.ctx,
        &actor,
        GetArchive::download(repo_ref(owner, repo), revision, format),
    )
    .await
    .map_err(|e| match e {
        cove_core::Error::Invalid { .. } => ApiError::not_found(),
        other => other.into(),
    })?;
    let mut response = axum::response::Response::new(Body::from_stream(download.into_stream()));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.content_type()),
    );
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{archive}\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

// ---------------------------------------------------------------------------------------------------
// Files of issues and comments

fn issue_target(owner: String, repo: String, index: i64) -> AttachmentTarget {
    AttachmentTarget {
        issue: IssueRef::new(repo_ref(owner, repo), index),
        comment: None,
    }
}

async fn comment_target(
    api: &Api,
    owner: String,
    repo: String,
    id: i64,
) -> Result<AttachmentTarget, ApiError> {
    let found = cove_core::repos::get_repository(&api.ctx, &cove_core::Actor::System, repo_ref(owner, repo))
        .await
        .map_err(|_| ApiError::not_found())?;
    Ok(issues::comment_target(&api.ctx, found.id, CommentId::new(id)).await?)
}

async fn list_assets(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
    target: AttachmentTarget,
) -> ApiResult {
    let items = issues::list_issue_attachments(&api.ctx, actor, target).await?;
    let urls = Urls::new(api);
    let path = full_name(owner, repo);
    let out: Vec<Value> = items
        .iter()
        .map(|a| attachment_json(&urls, &path, None, a))
        .collect();
    Ok(json(&out))
}

async fn upload_asset(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
    target: AttachmentTarget,
    params: &Params,
    mut multipart: Multipart,
) -> ApiResult {
    let (mut field, name, content_type) = next_file(&mut multipart, params.get("name")).await?;
    let mut upload = issues::begin_issue_attachment(&api.ctx, actor, target, &name, content_type).await?;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                if let Err(error) = upload.write(&chunk).await {
                    upload.abort().await;
                    return Err(too_large(error));
                }
            }
            Ok(None) => break,
            Err(error) => {
                upload.abort().await;
                return Err(malformed(error));
            }
        }
    }
    let made = upload.finish().await?;
    Ok(created(&attachment_json(
        &Urls::new(api),
        &full_name(owner, repo),
        None,
        &made,
    )))
}

async fn get_asset(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
    target: AttachmentTarget,
    id: i64,
) -> ApiResult {
    let found = issues::get_issue_attachment(&api.ctx, actor, target, attachment_id(id)).await?;
    Ok(json(&attachment_json(
        &Urls::new(api),
        &full_name(owner, repo),
        None,
        &found,
    )))
}

async fn edit_asset(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
    target: AttachmentTarget,
    id: i64,
    body: &[u8],
) -> ApiResult {
    let input: EditAttachmentOptions = json_body(body)?;
    let found = issues::get_issue_attachment(&api.ctx, actor, target, attachment_id(id)).await?;
    let renamed = attachments::rename_attachment(&api.ctx, actor, &found.uuid, &input.name).await?;
    Ok(created(&attachment_json(
        &Urls::new(api),
        &full_name(owner, repo),
        None,
        &renamed,
    )))
}

async fn delete_asset(api: &Api, actor: &cove_core::Actor, target: AttachmentTarget, id: i64) -> ApiResult {
    let found = issues::get_issue_attachment(&api.ctx, actor, target, attachment_id(id)).await?;
    attachments::delete_attachment(&api.ctx, actor, &found.uuid).await?;
    Ok(no_content())
}

type RepoIndex = Path<(String, String, i64)>;
type RepoIndexAsset = Path<(String, String, i64, i64)>;

async fn list_issue_assets(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): RepoIndex,
) -> ApiResult {
    list_assets(
        &api,
        &actor,
        &owner,
        &repo,
        issue_target(owner.clone(), repo.clone(), index),
    )
    .await
}

async fn upload_issue_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index)): RepoIndex,
    params: Params,
    multipart: Multipart,
) -> ApiResult {
    let target = issue_target(owner.clone(), repo.clone(), index);
    upload_asset(&api, &actor, &owner, &repo, target, &params, multipart).await
}

async fn get_issue_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): RepoIndexAsset,
) -> ApiResult {
    get_asset(
        &api,
        &actor,
        &owner,
        &repo,
        issue_target(owner.clone(), repo.clone(), index),
        id,
    )
    .await
}

async fn edit_issue_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): RepoIndexAsset,
    body: bytes::Bytes,
) -> ApiResult {
    let target = issue_target(owner.clone(), repo.clone(), index);
    edit_asset(&api, &actor, &owner, &repo, target, id, &body).await
}

async fn delete_issue_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, index, id)): RepoIndexAsset,
) -> ApiResult {
    delete_asset(&api, &actor, issue_target(owner, repo, index), id).await
}

async fn list_comment_assets(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): RepoIndex,
) -> ApiResult {
    let target = comment_target(&api, owner.clone(), repo.clone(), id).await?;
    list_assets(&api, &actor, &owner, &repo, target).await
}

async fn upload_comment_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id)): RepoIndex,
    params: Params,
    multipart: Multipart,
) -> ApiResult {
    let target = comment_target(&api, owner.clone(), repo.clone(), id).await?;
    upload_asset(&api, &actor, &owner, &repo, target, &params, multipart).await
}

async fn get_comment_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id, asset)): RepoIndexAsset,
) -> ApiResult {
    let target = comment_target(&api, owner.clone(), repo.clone(), id).await?;
    get_asset(&api, &actor, &owner, &repo, target, asset).await
}

async fn edit_comment_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id, asset)): RepoIndexAsset,
    body: bytes::Bytes,
) -> ApiResult {
    let target = comment_target(&api, owner.clone(), repo.clone(), id).await?;
    edit_asset(&api, &actor, &owner, &repo, target, asset, &body).await
}

async fn delete_comment_asset(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, id, asset)): RepoIndexAsset,
) -> ApiResult {
    let target = comment_target(&api, owner.clone(), repo.clone(), id).await?;
    delete_asset(&api, &actor, target, asset).await
}
