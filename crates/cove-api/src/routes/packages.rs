//! Packages (E23.4), in Gitea's shapes: list the packages of an owner, the versions of a package, one
//! version with its files, delete a version and link a package to a repository. The rules are in
//! `cove_core::packages`. Like Gitea, a "package" in these answers is one version of a package.
//! Publishing and downloading are the registry routes under `/api/packages` and `/v2` (`cove-transport`).
//! Deviations: only the types `generic` and `container` exist; the repository of a package is shown when
//! the caller may see it, else it is null.

use axum::extract::{Path, State};
use cove_core::packages::{
    self, ListVersions, PackageFile, PackageRef, PackageType, PackageVersion, VersionRef,
};
use cove_core::repos::{self, RepoRef};
use cove_core::{Actor, Error};
use http::StatusCode;
use serde_json::{Value, json};

use super::{json, json_status};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{GUser, Urls, repository, time};
use crate::paging::{Listed, PageCx};
use crate::params::Params;
use crate::registry::Routes;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/packages/{owner}", list_packages);
    routes.get("/packages/{owner}/{type}/{name}", list_package_versions);
    routes.get("/packages/{owner}/{type}/{name}/-/latest", latest_version);
    routes.post("/packages/{owner}/{type}/{name}/-/link/{repo_name}", link_package);
    routes.post("/packages/{owner}/{type}/{name}/-/unlink", unlink_package);
    routes.get("/packages/{owner}/{type}/{name}/{version}", get_package);
    routes.delete("/packages/{owner}/{type}/{name}/{version}", delete_package);
    routes.get(
        "/packages/{owner}/{type}/{name}/{version}/files",
        list_package_files,
    );
}

fn kind(text: &str) -> Result<PackageType, ApiError> {
    PackageType::parse(text).ok_or_else(ApiError::not_found)
}

/// Gitea's `Package`.
async fn package_json(api: &Api, actor: &Actor, urls: &Urls, v: &PackageVersion) -> Value {
    let repo = match v.repository {
        Some(id) => repos::get_repository(&api.ctx, actor, RepoRef::Id(id))
            .await
            .ok()
            .map(|r| repository(urls, &r)),
        None => None,
    };
    let creator = v.creator.as_ref().map_or_else(
        || (v.owner.id, v.owner.name.as_str()),
        |(id, name)| (*id, name.as_str()),
    );
    json!({
        "id": v.id.get(),
        "owner": GUser::basic(urls, v.owner.id, &v.owner.name),
        "repository": repo,
        "creator": GUser::basic(urls, creator.0, creator.1),
        "type": v.package_type,
        "name": v.name,
        "version": v.version,
        "created_at": time(v.created_at),
        "html_url": urls.html(&packages::version_path(v)),
    })
}

/// Gitea's `PackageFile`.
fn file_json(f: &PackageFile) -> Value {
    json!({
        "id": f.id.get(),
        "size": f.size,
        "name": f.name,
        "md5": f.md5,
        "sha1": f.sha1,
        "sha256": f.sha256,
        "sha512": f.sha512,
    })
}

async fn render(api: &Api, actor: &Actor, versions: &[PackageVersion]) -> Vec<Value> {
    let urls = Urls::new(api);
    let mut out = Vec::with_capacity(versions.len());
    for v in versions {
        out.push(package_json(api, actor, &urls, v).await);
    }
    out
}

/// `GET /packages/{owner}`: `type` and `q` filter.
async fn list_packages(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path(owner): Path<String>,
    cx: PageCx,
    params: Params,
) -> ApiResult {
    let package_type = params.get("type").map(kind).transpose()?;
    let query = params.get("q").map(str::to_owned).filter(|q| !q.is_empty());
    let listed = cx
        .collect(|page| {
            packages::list_versions(
                &api.ctx,
                &actor,
                ListVersions {
                    owner: owner.clone(),
                    package_type,
                    name: None,
                    query: query.clone(),
                    repository: None,
                    page,
                },
            )
        })
        .await?;
    let rendered = render(&api, &actor, &listed.items).await;
    cx.respond(Listed {
        items: rendered,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /packages/{owner}/{type}/{name}`.
async fn list_package_versions(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, package_type, name)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let package_type = kind(&package_type)?;
    let listed = cx
        .collect(|page| {
            packages::list_versions(
                &api.ctx,
                &actor,
                ListVersions {
                    owner: owner.clone(),
                    package_type: Some(package_type),
                    name: Some(name.clone()),
                    query: None,
                    repository: None,
                    page,
                },
            )
        })
        .await?;
    if listed.items.is_empty() && cx.page == 1 {
        // Like Gitea: a package that does not exist is not found.
        packages::latest_version(&api.ctx, &actor, PackageRef::new(&owner, package_type, &name)).await?;
    }
    let rendered = render(&api, &actor, &listed.items).await;
    cx.respond(Listed {
        items: rendered,
        total: listed.total,
        has_more: listed.has_more,
    })
}

/// `GET /packages/{owner}/{type}/{name}/-/latest`.
async fn latest_version(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, package_type, name)): Path<(String, String, String)>,
) -> ApiResult {
    let found = packages::latest_version(
        &api.ctx,
        &actor,
        PackageRef::new(owner, kind(&package_type)?, name),
    )
    .await?;
    Ok(json(&package_json(&api, &actor, &Urls::new(&api), &found).await))
}

/// `GET /packages/{owner}/{type}/{name}/{version}`.
async fn get_package(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, package_type, name, version)): Path<(String, String, String, String)>,
) -> ApiResult {
    let found = packages::get_version(
        &api.ctx,
        &actor,
        VersionRef::new(owner, kind(&package_type)?, name, version),
    )
    .await?;
    Ok(json(&package_json(&api, &actor, &Urls::new(&api), &found).await))
}

/// `DELETE /packages/{owner}/{type}/{name}/{version}`.
async fn delete_package(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, package_type, name, version)): Path<(String, String, String, String)>,
) -> ApiResult {
    packages::delete_version(
        &api.ctx,
        &actor,
        VersionRef::new(owner, kind(&package_type)?, name, version),
    )
    .await?;
    Ok(super::no_content())
}

/// `GET /packages/{owner}/{type}/{name}/{version}/files`.
async fn list_package_files(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, package_type, name, version)): Path<(String, String, String, String)>,
) -> ApiResult {
    let files = packages::list_files(
        &api.ctx,
        &actor,
        VersionRef::new(owner, kind(&package_type)?, name, version),
    )
    .await?;
    Ok(json(&files.iter().map(file_json).collect::<Vec<_>>()))
}

/// `POST /packages/{owner}/{type}/{name}/-/link/{repo_name}`: a repository of the same owner.
async fn link_package(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, package_type, name, repo_name)): Path<(String, String, String, String)>,
) -> ApiResult {
    let target = super::repos::repo_ref(owner.clone(), repo_name);
    packages::link_package(
        &api.ctx,
        &actor,
        PackageRef::new(owner, kind(&package_type)?, name),
        Some(target),
    )
    .await
    .map_err(|e| match e {
        Error::Invalid { .. } => ApiError::not_found(),
        other => other.into(),
    })?;
    Ok(json_status(StatusCode::CREATED, &json!({})))
}

/// `POST /packages/{owner}/{type}/{name}/-/unlink`.
async fn unlink_package(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, package_type, name)): Path<(String, String, String)>,
) -> ApiResult {
    packages::link_package(
        &api.ctx,
        &actor,
        PackageRef::new(owner, kind(&package_type)?, name),
        None,
    )
    .await?;
    Ok(json_status(StatusCode::CREATED, &json!({})))
}
