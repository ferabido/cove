//! The Git LFS page of a repository (E19.4): `/{owner}/{repo}/settings/lfs` shows what the repository stores
//! (objects and bytes, the quota), lists the objects and the file locks, deletes an object and breaks a
//! lock. The services (`cove_core::lfs`) decide; access follows the repository's settings.

use askama::Template;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::SignedInUser;
use cove_core::lfs;
use cove_core::repos::RepoRef;
use cove_core::{Ctx, Error};

use super::form::{ListQuery, next_link, page_request};
use super::repo_header::{FormErrors, RepoHeader, failure, settings_header};
use super::shell::Shell;
use crate::code_pages::human_size;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/settings/lfs", get(show))
        .route(
            "/{owner}/{repo}/settings/lfs/objects/{oid}/delete",
            post(delete_object),
        )
        .route("/{owner}/{repo}/settings/lfs/locks/{id}/unlock", post(unlock))
}

struct ObjectRow {
    oid: String,
    short: String,
    size: String,
    received: i64,
}

struct LockRow {
    id: String,
    path: String,
    owner: String,
    locked_at: String,
}

#[derive(Template)]
#[template(path = "pages/repo_settings/lfs.html")]
struct LfsPage {
    shell: Shell,
    repo: RepoHeader,
    section: &'static str,
    saved: bool,
    errors: FormErrors,
    enabled: bool,
    usage: String,
    quota: String,
    objects: Vec<ObjectRow>,
    next_url: Option<String>,
    locks: Vec<LockRow>,
}

async fn show(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/lfs");
    let header = match settings_header(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let repo = header.repo_ref();
    let summary = match lfs::summary(&ctx, user.actor(), repo.clone()).await {
        Ok(summary) => summary,
        Err(error) => return failure(&error, &path),
    };
    let objects = match lfs::list_objects(&ctx, user.actor(), repo.clone(), page_request(&query.cursor)).await
    {
        Ok(list) => list,
        Err(error) => return failure(&error, &path),
    };
    let locks = match lfs::list_repository_locks(
        &ctx,
        user.actor(),
        repo,
        lfs::LockQuery {
            path: None,
            id: None,
            cursor: None,
            limit: Some(100),
        },
    )
    .await
    {
        Ok(page) => page.locks,
        Err(error) => return failure(&error, &path),
    };
    render(&LfsPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "dashboard").await,
        repo: header,
        section: "lfs",
        saved: !query.saved.is_empty(),
        errors: FormErrors::default(),
        enabled: summary.enabled,
        usage: crate::i18n::tf2(
            "lfs.usage",
            "objects",
            &summary.objects.to_string(),
            "size",
            &human_size(summary.bytes),
        ),
        quota: crate::i18n::tf(
            "lfs.quota",
            "quota",
            &summary
                .quota_bytes
                .map_or_else(|| crate::i18n::t("lfs.unlimited").into_owned(), human_size),
        ),
        objects: objects
            .items
            .into_iter()
            .map(|o| ObjectRow {
                short: o.oid.chars().take(12).collect(),
                size: human_size(o.size),
                received: o.created_at.as_unix_millis() / 1000,
                oid: o.oid,
            })
            .collect(),
        next_url: next_link(&path, objects.next_cursor),
        locks: locks
            .into_iter()
            .map(|l| LockRow {
                id: l.id,
                path: l.path,
                owner: l.owner,
                locked_at: l.locked_at,
            })
            .collect(),
    })
}

async fn delete_object(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, oid)): Path<(String, String, String)>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/lfs");
    match lfs::remove_object(&ctx, user.actor(), RepoRef::name(&owner, &name), &oid).await {
        Ok(()) => Redirect::to(&format!("{path}?saved=1")).into_response(),
        Err(error) => failure(&error, &path),
    }
}

async fn unlock(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, String)>,
) -> Response {
    let path = format!("/{owner}/{name}/settings/lfs");
    match lfs::force_unlock(&ctx, user.actor(), RepoRef::name(&owner, &name), &id).await {
        Ok(_) => Redirect::to(&format!("{path}?saved=1")).into_response(),
        Err(error @ (Error::NotFound | Error::Forbidden | Error::Unauthenticated)) => failure(&error, &path),
        Err(error) => failure(&error, &path),
    }
}
