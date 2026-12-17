//! The wiki of a repository (E17.4), in Gitea's shapes: `GET /wiki/pages`, `GET`, `PATCH` and `DELETE
//! /wiki/page/{pageName}`, `POST /wiki/new` and `GET /wiki/revisions/{pageName}`.
//!
//! The rules are in `cove_core::wiki`. Deviations from Gitea: a page name may contain slashes (folders), sent
//! as `%2F` in `{pageName}`; the list has no `last_commit` (it would cost a history walk per page); the
//! `title` of an edit renames the page after the text is saved (two commits); `commit_count` counts at most
//! 100; `count` of the revisions is the number on the page; the wiki repository is created by the first
//! write (a wiki nobody wrote to has no pages and answers 404 for a page).

use axum::extract::{Path, State};
use base64ct::{Base64, Encoding};
use cove_core::PageRequest;
use cove_core::wiki::{
    self, DeletePage, GetPage, ListPages, ListRevisions, RenamePage, WikiPage, WikiRevision, WriteMode,
    WritePage,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{created, json, no_content};
use crate::Api;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::model::{Urls, time_opt};
use crate::paging::PageCx;
use crate::params::json_body;
use crate::registry::Routes;
use crate::routes::repos::repo_ref;

pub(crate) fn register(routes: &mut Routes) {
    routes.get("/repos/{owner}/{repo}/wiki/pages", list_pages);
    routes.post("/repos/{owner}/{repo}/wiki/new", create_page);
    routes.get("/repos/{owner}/{repo}/wiki/page/{pageName}", get_page);
    routes.patch("/repos/{owner}/{repo}/wiki/page/{pageName}", edit_page);
    routes.delete("/repos/{owner}/{repo}/wiki/page/{pageName}", delete_page);
    routes.get("/repos/{owner}/{repo}/wiki/revisions/{pageName}", revisions);
}

fn commit_user(r: &WikiRevision) -> Value {
    json!({
        "name": r.author_name,
        "email": r.author_email,
        "date": time_opt(r.time),
    })
}

/// Gitea's `WikiCommit`.
fn commit_json(r: &WikiRevision) -> Value {
    json!({
        "sha": r.commit,
        "message": r.message,
        "author": commit_user(r),
        "commiter": commit_user(r),
    })
}

fn html_url(urls: &Urls, owner: &str, repo: &str, name: &str) -> String {
    urls.html(&format!("/{owner}/{repo}/wiki/{name}"))
}

/// A page's text the way Gitea shows it: the page of the sidebar or footer.
fn text_of(page: Option<WikiPage>) -> String {
    page.map(|p| p.content).unwrap_or_default()
}

/// Gitea's `WikiPage`.
async fn page_json(
    api: &Api,
    actor: &cove_core::Actor,
    owner: &str,
    repo: &str,
    page: WikiPage,
) -> Result<Value, ApiError> {
    let urls = Urls::new(api);
    let target = repo_ref(owner.to_owned(), repo.to_owned());
    let layout = wiki::get_layout(&api.ctx, actor, target.clone()).await?;
    let count = wiki::history(
        &api.ctx,
        actor,
        ListRevisions {
            repo: target,
            name: page.name.clone(),
            page: PageRequest::first().with_limit(100),
        },
    )
    .await
    .map_or(0, |list| list.items.len());
    Ok(json!({
        "title": wiki::display_name(&page.name),
        "html_url": html_url(&urls, owner, repo, &page.name),
        "sub_url": page.name,
        "commit_count": count,
        "content_base64": Base64::encode_string(page.content.as_bytes()),
        "footer": text_of(layout.footer),
        "sidebar": text_of(layout.sidebar),
        "last_commit": page.last_revision.as_ref().map(commit_json),
    }))
}

/// `GET /repos/{owner}/{repo}/wiki/pages`.
async fn list_pages(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner.clone(), repo.clone());
    let urls = Urls::new(&api);
    let listed = cx
        .collect(|page| {
            let target = target.clone();
            let (api, actor) = (&api, &actor);
            async move {
                wiki::list_pages(&api.ctx, actor, ListPages { repo: target, page })
                    .await
                    .map(|list| list.pages)
            }
        })
        .await?;
    cx.respond(listed.map(|p| {
        json!({
            "title": wiki::display_name(&p.name),
            "html_url": html_url(&urls, &owner, &repo, &p.name),
            "sub_url": p.name,
        })
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct WikiPageOptions {
    title: String,
    content_base64: String,
    message: String,
}

fn decode(text: &str) -> Result<String, ApiError> {
    let bytes = Base64::decode_vec(text.trim())
        .map_err(|_| ApiError::bad_request("content_base64 is not valid base64"))?;
    String::from_utf8(bytes).map_err(|_| ApiError::bad_request("the content is not UTF-8 text"))
}

/// Gitea answers 400 for a page that exists already.
fn exists_as_bad_request(error: cove_core::Error) -> ApiError {
    match error {
        cove_core::Error::Conflict {
            code: wiki::codes::PAGE_EXISTS,
        } => ApiError::bad_request("page already exists"),
        other => other.into(),
    }
}

/// `POST /repos/{owner}/{repo}/wiki/new`.
async fn create_page(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo)): Path<(String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: WikiPageOptions = json_body(&body)?;
    if input.title.trim().is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    let content = decode(&input.content_base64)?;
    let done = wiki::write_page(
        &api.ctx,
        &actor,
        WritePage {
            repo: repo_ref(owner.clone(), repo.clone()),
            name: input.title,
            content,
            message: Some(input.message).filter(|m| !m.trim().is_empty()),
            expected_sha: None,
            mode: WriteMode::Create,
        },
    )
    .await
    .map_err(exists_as_bad_request)?;
    Ok(created(&page_json(&api, &actor, &owner, &repo, done.page).await?))
}

/// `GET /repos/{owner}/{repo}/wiki/page/{pageName}`.
async fn get_page(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    let page = wiki::get_page(
        &api.ctx,
        &actor,
        GetPage {
            repo: repo_ref(owner.clone(), repo.clone()),
            name,
            revision: None,
        },
    )
    .await?;
    Ok(json(&page_json(&api, &actor, &owner, &repo, page).await?))
}

/// `PATCH /repos/{owner}/{repo}/wiki/page/{pageName}`: the text is saved, then the page is renamed when
/// `title` names another page.
async fn edit_page(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
    body: bytes::Bytes,
) -> ApiResult {
    let input: WikiPageOptions = json_body(&body)?;
    let target = repo_ref(owner.clone(), repo.clone());
    let content = decode(&input.content_base64)?;
    let message = Some(input.message).filter(|m| !m.trim().is_empty());
    let mut done = wiki::write_page(
        &api.ctx,
        &actor,
        WritePage {
            repo: target.clone(),
            name: name.clone(),
            content,
            message: message.clone(),
            expected_sha: None,
            mode: WriteMode::Update,
        },
    )
    .await?;
    let wanted = input.title.trim();
    if !wanted.is_empty() {
        let new_name = wiki::canonical_name(wanted).map_err(|code| ApiError::invalid("title", code))?;
        if new_name != done.page.name {
            done = wiki::rename_page(
                &api.ctx,
                &actor,
                RenamePage {
                    repo: target,
                    name: done.page.name.clone(),
                    new_name,
                    message,
                    expected_sha: None,
                },
            )
            .await
            .map_err(exists_as_bad_request)?;
        }
    }
    Ok(json(&page_json(&api, &actor, &owner, &repo, done.page).await?))
}

/// `DELETE /repos/{owner}/{repo}/wiki/page/{pageName}`.
async fn delete_page(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
) -> ApiResult {
    wiki::delete_page(
        &api.ctx,
        &actor,
        DeletePage {
            repo: repo_ref(owner, repo),
            name,
            message: None,
            expected_sha: None,
        },
    )
    .await?;
    Ok(no_content())
}

/// `GET /repos/{owner}/{repo}/wiki/revisions/{pageName}`: `{commits, count}`.
async fn revisions(
    State(api): State<Api>,
    Caller(actor): Caller,
    Path((owner, repo, name)): Path<(String, String, String)>,
    cx: PageCx,
) -> ApiResult {
    let target = repo_ref(owner, repo);
    let listed = cx
        .collect(|page| {
            let (target, name) = (target.clone(), name.clone());
            let (api, actor) = (&api, &actor);
            async move {
                wiki::history(
                    &api.ctx,
                    actor,
                    ListRevisions {
                        repo: target,
                        name,
                        page,
                    },
                )
                .await
            }
        })
        .await?;
    cx.respond_with(
        listed.map(|r| commit_json(&r)),
        |commits| json!({"count": commits.len(), "commits": commits}),
    )
}
