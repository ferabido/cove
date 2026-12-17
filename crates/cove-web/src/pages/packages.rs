//! The package pages (E23.1): `/{owner}/-/packages` lists the packages of a user or organization,
//! `/{owner}/-/packages/{type}/{name}/{version}` shows one version with its files, install instructions
//! and a link to the repository it belongs to. Read-only: publishing is done with the registry clients and
//! deleting with the tools. The service decides who sees what; names and versions are user content and
//! escaped by the templates.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::response::Response;
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::packages::{self, ListPackages, PackageType, VersionRef};
use cove_core::repos::{self, RepoRef};
use cove_core::{Ctx, Error};

use super::form::{ListQuery, next_link, page_request};
use super::repo_header::failure;
use super::shell::Shell;
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/-/packages", get(list))
        .route("/{owner}/-/packages/{kind}/{name}", get(latest))
        .route("/{owner}/-/packages/{kind}/{name}/{version}", get(show))
}

struct PackageRow {
    name: String,
    kind: String,
    latest: String,
    versions: u64,
    url: String,
}

#[derive(Template)]
#[template(path = "pages/packages/list.html")]
struct ListPage {
    shell: Shell,
    owner: String,
    rows: Vec<PackageRow>,
    next_url: Option<String>,
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(owner): Path<String>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let page = match packages::list_packages(
        &ctx,
        viewer.actor(),
        ListPackages {
            owner: owner.clone(),
            page: page_request(&query.cursor),
            ..Default::default()
        },
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return failure(&error, &path),
    };
    let rows = page
        .items
        .iter()
        .map(|p| PackageRow {
            url: format!("/{}/-/packages/{}/{}", owner, p.package_type, encode(&p.name)),
            name: p.name.clone(),
            kind: p.package_type.clone(),
            latest: p.latest_version.clone().unwrap_or_default(),
            versions: p.version_count,
        })
        .collect();
    render(&ListPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        next_url: next_link(&format!("/{owner}/-/packages"), page.next_cursor),
        owner,
        rows,
    })
}

struct FileRow {
    name: String,
    size: u64,
    sha256: String,
}

#[derive(Template)]
#[template(path = "pages/packages/show.html")]
struct ShowPage {
    shell: Shell,
    owner: String,
    kind: String,
    name: String,
    version: String,
    install: String,
    created: String,
    downloads: u64,
    size: u64,
    repository: Option<(String, String)>,
    files: Vec<FileRow>,
    versions: Vec<(String, String)>,
}

async fn latest(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, kind, name)): Path<(String, String, String)>,
    original: OriginalUri,
) -> Response {
    let path = original.0.path().to_owned();
    let Some(package_type) = PackageType::parse(&kind) else {
        return failure(&Error::NotFound, &path);
    };
    match packages::latest_version(
        &ctx,
        viewer.actor(),
        packages::PackageRef::new(&owner, package_type, &name),
    )
    .await
    {
        Ok(version) => axum::response::IntoResponse::into_response(axum::response::Redirect::to(
            &packages::version_path(&version),
        )),
        Err(error) => failure(&error, &path),
    }
}

async fn show(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, kind, name, version)): Path<(String, String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path().to_owned();
    let Some(package_type) = PackageType::parse(&kind) else {
        return failure(&Error::NotFound, &path);
    };
    let reference = VersionRef::new(&owner, package_type, &name, &version);
    let found = match packages::get_version(&ctx, viewer.actor(), reference.clone()).await {
        Ok(found) => found,
        Err(error) => return failure(&error, &path),
    };
    let files = match packages::list_files(&ctx, viewer.actor(), reference).await {
        Ok(files) => files,
        Err(error) => return failure(&error, &path),
    };
    let repository = match found.repository {
        Some(id) => repos::get_repository(&ctx, viewer.actor(), RepoRef::Id(id))
            .await
            .ok()
            .map(|r| (r.full_name.clone(), format!("/{}", r.full_name))),
        None => None,
    };
    let versions = packages::list_versions(
        &ctx,
        viewer.actor(),
        packages::ListVersions {
            owner: owner.clone(),
            package_type: Some(package_type),
            name: Some(name.clone()),
            page: cove_core::PageRequest::first().with_limit(20),
            ..Default::default()
        },
    )
    .await
    .map(|page| {
        page.items
            .iter()
            .map(|v| (v.version.clone(), packages::version_path(v)))
            .collect()
    })
    .unwrap_or_default();
    let base = ctx.base_url();
    render(&ShowPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        install: packages::install_hint(&found, &base),
        created: i18n::date(found.created_at.as_unix_millis() / 1000),
        downloads: found.download_count,
        size: found.size,
        owner,
        kind,
        name,
        version,
        repository,
        files: files
            .into_iter()
            .map(|f| FileRow {
                name: f.name,
                size: f.size,
                sha256: f.sha256,
            })
            .collect(),
        versions,
    })
}
