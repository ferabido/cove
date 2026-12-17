//! The wiki pages (E17.2): `/{owner}/{repo}/wiki` shows `Home`, `/wiki/{name}` a page (folders are part of
//! the name), `/wiki/_pages` lists them and takes a picture upload, `/wiki/_new`, `/wiki/_edit/{name}` and
//! `/wiki/_delete/{name}` change them. `_`-pages are routes of their own, so page names never start with
//! one (the service refuses such names). `/wiki/raw/{path}` serves the pictures, `/wiki/_preview` renders
//! the editor's preview with the wiki links expanded.
//!
//! The text is user content: it goes through the Markdown renderer (sanitizing) after the wiki links were
//! turned into Markdown, and the files are served through [`crate::security::user_content_response`].

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Multipart, OriginalUri, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::wiki::{
    self, CompareRevisions, DeletePage, GetPage, ListPages, ListRevisions, RevertPage, SearchPages,
    UploadAsset, WikiPage, WriteMode, WritePage, canonical_name,
};
use cove_core::{Ctx, Error, PageRequest};
use serde::Deserialize;

use super::repo_header::{self, FormErrors, RepoHeader, unprocessable};
use super::shell::Shell;
use crate::code_pages::enc_path;
use crate::i18n;
use crate::render;

const PAGE_SIZE: u32 = 50;
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_UPLOAD_BYTES: usize = 9 * 1024 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/wiki", get(home))
        .route("/{owner}/{repo}/wiki/_pages", get(pages))
        .route("/{owner}/{repo}/wiki/_new", get(new_page).post(create))
        .route("/{owner}/{repo}/wiki/_edit/{*page}", get(edit_page).post(edit))
        .route(
            "/{owner}/{repo}/wiki/_delete/{*page}",
            get(delete_page).post(delete),
        )
        .route(
            "/{owner}/{repo}/wiki/_upload",
            post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
        .route("/{owner}/{repo}/wiki/_preview", post(preview))
        .route("/{owner}/{repo}/wiki/_search", get(search))
        .route("/{owner}/{repo}/wiki/_history/{*page}", get(history))
        .route("/{owner}/{repo}/wiki/_compare/{*page}", get(compare))
        .route("/{owner}/{repo}/wiki/_revision/{commit}/{*page}", get(revision))
        .route("/{owner}/{repo}/wiki/_revert/{*page}", post(revert))
        .route("/{owner}/{repo}/wiki/raw/{*path}", get(raw))
        .route("/{owner}/{repo}/wiki/{*page}", get(show))
}

/// The wiki base path of a repository.
fn base(owner: &str, name: &str) -> String {
    format!("/{owner}/{name}/wiki")
}

fn page_url(owner: &str, name: &str, page: &str) -> String {
    format!("{}/{}", base(owner, name), enc_path(page))
}

async fn header_for(
    ctx: &Ctx,
    viewer: &Viewer,
    owner: &str,
    name: &str,
    path: &str,
) -> Result<RepoHeader, Response> {
    let header = repo_header::load(ctx, viewer, owner, name, "wiki", path).await?;
    if !header.wiki_enabled {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    Ok(header)
}

/// Whether the viewer may write the wiki (the buttons only; the services check again).
async fn can_write(ctx: &Ctx, viewer: &Viewer, header: &RepoHeader) -> bool {
    viewer.is_signed_in()
        && wiki::get_layout(ctx, viewer.actor(), header.repo_ref())
            .await
            .is_ok_and(|layout| layout.can_write)
}

fn done_text(key: &str) -> Option<String> {
    match key {
        "created" | "updated" | "deleted" | "unchanged" | "reverted" => {
            Some(i18n::t(&format!("wiki.done_{key}")).into_owned())
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------
// Show

struct PageView {
    name: String,
    title: String,
    html: String,
    edit_url: String,
    delete_url: String,
    history_url: String,
    last_edit: Option<String>,
}

fn view(header: &RepoHeader, page: &WikiPage) -> PageView {
    let html = super::markup::render_wiki(&header.owner, &header.name, Some(&page.sha), &page.content)
        .html()
        .to_owned();
    PageView {
        name: page.name.clone(),
        title: page.title.clone(),
        html,
        edit_url: format!(
            "{}/_edit/{}",
            base(&header.owner, &header.name),
            enc_path(&page.name)
        ),
        history_url: format!(
            "{}/_history/{}",
            base(&header.owner, &header.name),
            enc_path(&page.name)
        ),
        delete_url: format!(
            "{}/_delete/{}",
            base(&header.owner, &header.name),
            enc_path(&page.name)
        ),
        last_edit: page.last_revision.as_ref().and_then(|r| {
            r.time.map(|time| {
                i18n::tf2(
                    "wiki.last_edit",
                    "author",
                    &r.author_name,
                    "when",
                    &i18n::ago(time.as_unix_millis() / 1000),
                )
            })
        }),
    }
}

#[derive(Template)]
#[template(path = "pages/wiki/show.html")]
struct ShowPage {
    shell: Shell,
    repo: RepoHeader,
    page: Option<PageView>,
    missing_name: String,
    sidebar: Option<String>,
    footer: Option<String>,
    can_write: bool,
    done: Option<String>,
    pages_url: String,
    search_url: String,
    new_url: String,
    create_url: String,
}

#[derive(Default, Deserialize)]
struct DoneQuery {
    #[serde(default)]
    done: String,
}

async fn show_page(
    ctx: Ctx,
    viewer: Viewer,
    owner: String,
    repo: String,
    name: String,
    done: String,
    uri: axum::http::Uri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let Ok(name) = canonical_name(&name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let layout = match wiki::get_layout(&ctx, viewer.actor(), header.repo_ref()).await {
        Ok(layout) => layout,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let page = match wiki::get_page_if_exists(
        &ctx,
        viewer.actor(),
        GetPage {
            repo: header.repo_ref(),
            name: name.clone(),
            revision: None,
        },
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let html_of = |p: &Option<WikiPage>| {
        p.as_ref().map(|p| {
            super::markup::render_wiki(&header.owner, &header.name, Some(&p.sha), &p.content)
                .html()
                .to_owned()
        })
    };
    let missing = page.is_none();
    let rendered = ShowPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        page: page.as_ref().map(|p| view(&header, p)),
        missing_name: if missing { name.clone() } else { String::new() },
        sidebar: html_of(&layout.sidebar),
        footer: html_of(&layout.footer),
        can_write: layout.can_write && viewer.is_signed_in(),
        done: done_text(&done),
        pages_url: format!("{}/_pages", base(&owner, &repo)),
        search_url: format!("{}/_search", base(&owner, &repo)),
        new_url: format!("{}/_new", base(&owner, &repo)),
        create_url: format!("{}/_new?name={}", base(&owner, &repo), enc_path(&name)),
        repo: header,
    };
    let response = render(&rendered);
    // A missing page other than the front page is a 404 (the page still offers to create it).
    if missing && name != wiki::HOME {
        let mut response = response;
        *response.status_mut() = StatusCode::NOT_FOUND;
        return response;
    }
    response
}

async fn home(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo)): Path<(String, String)>,
    Query(query): Query<DoneQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    show_page(ctx, viewer, owner, repo, wiki::HOME.to_owned(), query.done, uri).await
}

async fn show(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo, page)): Path<(String, String, String)>,
    Query(query): Query<DoneQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    show_page(ctx, viewer, owner, repo, page, query.done, uri).await
}

// ---------------------------------------------------------------------------------------------------
// List

struct ListItem {
    title: String,
    name: String,
    url: String,
}

#[derive(Template)]
#[template(path = "pages/wiki/pages.html")]
struct PagesPage {
    shell: Shell,
    repo: RepoHeader,
    items: Vec<ListItem>,
    truncated: bool,
    can_write: bool,
    notice: Option<String>,
    failed: bool,
    next_url: Option<String>,
    new_url: String,
    upload_url: String,
    back_url: String,
}

#[derive(Default, Deserialize)]
struct ListQuery {
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    uploaded: String,
    #[serde(default)]
    error: String,
}

async fn pages(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let request = match query.cursor.parse::<cove_core::Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let list = match wiki::list_pages(
        &ctx,
        viewer.actor(),
        ListPages {
            repo: header.repo_ref(),
            page: request,
        },
    )
    .await
    {
        Ok(list) => list,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let writes = can_write(&ctx, &viewer, &header).await;
    let items = list
        .pages
        .items
        .iter()
        .map(|p| ListItem {
            title: p.title.clone(),
            name: p.name.clone(),
            url: page_url(&owner, &repo, &p.name),
        })
        .collect();
    let next_url = list.pages.next_cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("{}/_pages?{query}", base(&owner, &repo))
    });
    render(&PagesPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        items,
        truncated: list.truncated,
        can_write: writes,
        notice: (!query.uploaded.is_empty()).then(|| i18n::tf("wiki.uploaded", "path", &query.uploaded)),
        failed: query.error == "upload",
        next_url,
        new_url: format!("{}/_new", base(&owner, &repo)),
        upload_url: format!("{}/_upload?_csrf={}", base(&owner, &repo), viewer.csrf().as_str()),
        back_url: base(&owner, &repo),
        repo: header,
    })
}

// ---------------------------------------------------------------------------------------------------
// Form (new, edit)

#[derive(Default)]
struct Fields {
    name: String,
    content: String,
    message: String,
    sha: String,
}

impl Fields {
    fn parse(raw: &[u8]) -> Option<Fields> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(raw).ok()?;
        let mut fields = Fields::default();
        for (key, value) in pairs {
            match key.as_str() {
                "name" => fields.name = value.trim().to_owned(),
                "content" => fields.content = value,
                "message" => fields.message = value.trim().to_owned(),
                "sha" => fields.sha = value.trim().to_owned(),
                _ => {}
            }
        }
        Some(fields)
    }
}

#[derive(Template)]
#[template(path = "pages/wiki/form.html")]
struct FormPage {
    shell: Shell,
    repo: RepoHeader,
    heading: String,
    action: String,
    submit: String,
    cancel_url: String,
    repo_path: String,
    preview_url: String,
    name_editable: bool,
    fields: Fields,
    errors: FormErrors,
}

#[allow(clippy::too_many_arguments)]
async fn form_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    path: &str,
    heading: String,
    action: String,
    submit: String,
    cancel_url: String,
    name_editable: bool,
    fields: Fields,
    errors: FormErrors,
) -> Response {
    let refused = errors.any();
    unprocessable(
        render(&FormPage {
            shell: Shell::new(ctx, viewer, path, "").await,
            preview_url: format!("{}/_preview", base(&header.owner, &header.name)),
            repo_path: format!("{}/{}", header.owner, header.name),
            cancel_url,
            repo: header,
            heading,
            action,
            submit,
            name_editable,
            fields,
            errors,
        }),
        refused,
    )
}

#[derive(Default, Deserialize)]
struct NewQuery {
    #[serde(default)]
    name: String,
}

async fn new_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo)): Path<(String, String)>,
    Query(query): Query<NewQuery>,
) -> Response {
    let path = format!("{}/_new", base(&owner, &repo));
    let header = match header_for(&ctx, user.viewer(), &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !can_write(&ctx, user.viewer(), &header).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let fields = Fields {
        name: query.name,
        ..Fields::default()
    };
    form_view(
        &ctx,
        user.viewer(),
        header,
        &path,
        i18n::t("wiki.new_page").into_owned(),
        path.clone(),
        i18n::t("wiki.create").into_owned(),
        base(&owner, &repo),
        true,
        fields,
        FormErrors::default(),
    )
    .await
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("{}/_new", base(&owner, &repo));
    let header = match header_for(&ctx, user.viewer(), &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let result = wiki::write_page(
        &ctx,
        user.actor(),
        WritePage {
            repo: header.repo_ref(),
            name: fields.name.clone(),
            content: fields.content.clone(),
            message: Some(fields.message.clone()).filter(|m| !m.is_empty()),
            expected_sha: None,
            mode: WriteMode::Create,
        },
    )
    .await;
    match result {
        Ok(done) => Redirect::to(&format!(
            "{}?done=created",
            page_url(&owner, &repo, &done.page.name)
        ))
        .into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            form_view(
                &ctx,
                user.viewer(),
                header,
                &path,
                i18n::t("wiki.new_page").into_owned(),
                path.clone(),
                i18n::t("wiki.create").into_owned(),
                base(&owner, &repo),
                true,
                fields,
                errors,
            )
            .await
        }
    }
}

async fn edit_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    path: &str,
    fields: Fields,
    errors: FormErrors,
) -> Response {
    let cancel = page_url(&header.owner, &header.name, &fields.name);
    let action = format!(
        "{}/_edit/{}",
        base(&header.owner, &header.name),
        enc_path(&fields.name)
    );
    form_view(
        ctx,
        viewer,
        header,
        path,
        i18n::t("wiki.edit").into_owned(),
        action,
        i18n::t("wiki.save").into_owned(),
        cancel,
        false,
        fields,
        errors,
    )
    .await
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo, page)): Path<(String, String, String)>,
) -> Response {
    let path = format!("{}/_edit/{}", base(&owner, &repo), enc_path(&page));
    let header = match header_for(&ctx, user.viewer(), &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !can_write(&ctx, user.viewer(), &header).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let found = match wiki::get_page(
        &ctx,
        user.actor(),
        GetPage {
            repo: header.repo_ref(),
            name: page,
            revision: None,
        },
    )
    .await
    {
        Ok(found) => found,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let fields = Fields {
        name: found.name,
        content: found.content,
        message: String::new(),
        sha: found.sha,
    };
    edit_view(&ctx, user.viewer(), header, &path, fields, FormErrors::default()).await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo, page)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(mut fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    fields.name = page.clone();
    let path = format!("{}/_edit/{}", base(&owner, &repo), enc_path(&page));
    let header = match header_for(&ctx, user.viewer(), &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let result = wiki::write_page(
        &ctx,
        user.actor(),
        WritePage {
            repo: header.repo_ref(),
            name: page,
            content: fields.content.clone(),
            message: Some(fields.message.clone()).filter(|m| !m.is_empty()),
            expected_sha: Some(fields.sha.clone()).filter(|s| !s.is_empty()),
            mode: WriteMode::Update,
        },
    )
    .await;
    match result {
        Ok(done) => {
            let what = if done.commit.is_some() {
                "updated"
            } else {
                "unchanged"
            };
            Redirect::to(&format!(
                "{}?done={what}",
                page_url(&owner, &repo, &done.page.name)
            ))
            .into_response()
        }
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            edit_view(&ctx, user.viewer(), header, &path, fields, errors).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete

#[derive(Template)]
#[template(path = "pages/wiki/delete.html")]
struct DeletePageView {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    name: String,
    action: String,
    cancel_url: String,
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo, page)): Path<(String, String, String)>,
) -> Response {
    let path = format!("{}/_delete/{}", base(&owner, &repo), enc_path(&page));
    let header = match header_for(&ctx, user.viewer(), &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !can_write(&ctx, user.viewer(), &header).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let found = match wiki::get_page(
        &ctx,
        user.actor(),
        GetPage {
            repo: header.repo_ref(),
            name: page,
            revision: None,
        },
    )
    .await
    {
        Ok(found) => found,
        Err(error) => return repo_header::failure(&error, &path),
    };
    render(&DeletePageView {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        title: found.title,
        cancel_url: page_url(&owner, &repo, &found.name),
        name: found.name,
        action: path,
        repo: header,
    })
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo, page)): Path<(String, String, String)>,
) -> Response {
    let path = format!("{}/_delete/{}", base(&owner, &repo), enc_path(&page));
    let header = match header_for(&ctx, user.viewer(), &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    match wiki::delete_page(
        &ctx,
        user.actor(),
        DeletePage {
            repo: header.repo_ref(),
            name: page,
            message: None,
            expected_sha: None,
        },
    )
    .await
    {
        Ok(_) => Redirect::to(&format!("{}?done=deleted", base(&owner, &repo))).into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}

// ---------------------------------------------------------------------------------------------------
// Pictures, preview

async fn upload(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo)): Path<(String, String)>,
    mut multipart: Multipart,
) -> Response {
    let back = |what: &str| Redirect::to(&format!("{}/_pages?{what}", base(&owner, &repo))).into_response();
    let mut target = String::new();
    let mut file: Option<(String, Vec<u8>)> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(_) => return back("error=upload"),
        };
        match field.name() {
            Some("path") => match field.text().await {
                Ok(text) => target = text.trim().to_owned(),
                Err(_) => return back("error=upload"),
            },
            Some("file") => {
                let name = field.file_name().unwrap_or("file").to_owned();
                match field.bytes().await {
                    Ok(bytes) => file = Some((name, bytes.to_vec())),
                    Err(_) => return back("error=upload"),
                }
            }
            _ => {}
        }
    }
    let Some((file_name, data)) = file else {
        return back("error=upload");
    };
    if target.is_empty() {
        target = format!("images/{file_name}");
    }
    match wiki::upload_asset(
        &ctx,
        user.actor(),
        UploadAsset {
            repo: cove_core::repos::RepoRef::name(owner.clone(), repo.clone()),
            path: target.clone(),
            data,
            message: None,
        },
    )
    .await
    {
        Ok(path) => {
            let query = serde_urlencoded::to_string([("uploaded", path.as_str())]).unwrap_or_default();
            back(&query)
        }
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => back("error=upload"),
    }
}

async fn raw(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo, file)): Path<(String, String, String)>,
) -> Response {
    let path = format!("{}/raw/{}", base(&owner, &repo), enc_path(&file));
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    match wiki::read_asset(&ctx, viewer.actor(), header.repo_ref(), &file).await {
        Ok(asset) => {
            let inline = asset.content_type.starts_with("image/");
            let name = file.rsplit('/').next().unwrap_or("file").to_owned();
            crate::security::user_content_response(asset.content_type, Some(&name), !inline, asset.data)
        }
        Err(Error::Invalid { .. }) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}

async fn preview(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    #[derive(Deserialize, Default)]
    struct Form {
        #[serde(default)]
        text: String,
    }
    let Ok(form) = serde_urlencoded::from_bytes::<Form>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("{}/_preview", base(&owner, &repo));
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !can_write(&ctx, &viewer, &header).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    let html = super::markup::render_wiki(&owner, &repo, None, &form.text)
        .html()
        .to_owned();
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html).into_response()
}

// ---------------------------------------------------------------------------------------------------
// History (E17.3)

struct RevisionRow {
    short: String,
    summary: String,
    author: String,
    when: String,
    view_url: String,
    compare_url: String,
}

fn short(commit: &str) -> String {
    commit.chars().take(8).collect()
}

fn revision_row(owner: &str, repo: &str, name: &str, r: &wiki::WikiRevision) -> RevisionRow {
    let seconds = r.time.map(|t| t.as_unix_millis() / 1000);
    RevisionRow {
        short: short(&r.commit),
        summary: r.summary.clone(),
        author: r.author_name.clone(),
        when: seconds.map(i18n::ago).unwrap_or_default(),
        view_url: format!("{}/_revision/{}/{}", base(owner, repo), r.commit, enc_path(name)),
        compare_url: format!(
            "{}/_compare/{}?to={}",
            base(owner, repo),
            enc_path(name),
            r.commit
        ),
    }
}

#[derive(Template)]
#[template(path = "pages/wiki/history.html")]
struct HistoryPage {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    page_url: String,
    rows: Vec<RevisionRow>,
    next_url: Option<String>,
}

#[derive(Default, Deserialize)]
struct HistoryQuery {
    #[serde(default)]
    cursor: String,
}

async fn history(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo, page)): Path<(String, String, String)>,
    Query(query): Query<HistoryQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let Ok(name) = canonical_name(&page) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let request = match query.cursor.parse::<cove_core::Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(30),
        _ => PageRequest::first().with_limit(30),
    };
    let list = match wiki::history(
        &ctx,
        viewer.actor(),
        ListRevisions {
            repo: header.repo_ref(),
            name: name.clone(),
            page: request,
        },
    )
    .await
    {
        Ok(list) => list,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let next_url = list.next_cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("{}/_history/{}?{query}", base(&owner, &repo), enc_path(&name))
    });
    render(&HistoryPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        title: wiki::title_of(&name),
        page_url: page_url(&owner, &repo, &name),
        rows: list
            .items
            .iter()
            .map(|r| revision_row(&owner, &repo, &name, r))
            .collect(),
        next_url,
        repo: header,
    })
}

struct DiffRow {
    class: &'static str,
    sign: &'static str,
    text: String,
}

#[derive(Template)]
#[template(path = "pages/wiki/compare.html")]
struct ComparePage {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    history_url: String,
    from: Option<String>,
    to: String,
    insertions: usize,
    deletions: usize,
    rows: Vec<DiffRow>,
}

#[derive(Default, Deserialize)]
struct CompareQuery {
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
}

async fn compare(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo, page)): Path<(String, String, String)>,
    Query(query): Query<CompareQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    use cove_core::code::LineKind;
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let Ok(name) = canonical_name(&page) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let compared = match wiki::compare_revisions(
        &ctx,
        viewer.actor(),
        CompareRevisions {
            repo: header.repo_ref(),
            name: name.clone(),
            from: Some(query.from).filter(|f| !f.is_empty()),
            to: Some(query.to).filter(|t| !t.is_empty()),
        },
    )
    .await
    {
        Ok(compared) => compared,
        Err(Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, &path),
    };
    let mut rows = Vec::new();
    if let Some(file) = &compared.file {
        for hunk in file.hunks.iter().flatten() {
            rows.push(DiffRow {
                class: "hunk",
                sign: "",
                text: format!(
                    "@@ -{},{} +{},{} @@ {}",
                    hunk.old_start, hunk.old_lines, hunk.new_start, hunk.new_lines, hunk.heading
                ),
            });
            for line in &hunk.lines {
                let (class, sign) = match line.kind {
                    LineKind::Addition => ("add", "+"),
                    LineKind::Deletion => ("del", "-"),
                    LineKind::Context => ("ctx", " "),
                    LineKind::NoNewline => ("ctx", "\\"),
                };
                rows.push(DiffRow {
                    class,
                    sign,
                    text: line.text.clone(),
                });
            }
        }
    }
    let (insertions, deletions) = compared
        .file
        .as_ref()
        .map_or((0, 0), |f| (f.insertions.unwrap_or(0), f.deletions.unwrap_or(0)));
    render(&ComparePage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        title: wiki::title_of(&name),
        history_url: format!("{}/_history/{}", base(&owner, &repo), enc_path(&name)),
        from: compared.from.as_deref().map(short),
        to: short(&compared.to),
        insertions,
        deletions,
        rows,
        repo: header,
    })
}

#[derive(Template)]
#[template(path = "pages/wiki/revision.html")]
struct RevisionPage {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    commit: String,
    short: String,
    html: String,
    can_write: bool,
    revert_url: String,
    history_url: String,
    page_url: String,
    compare_url: String,
}

async fn revision(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo, commit, page)): Path<(String, String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let found = match wiki::get_page(
        &ctx,
        viewer.actor(),
        GetPage {
            repo: header.repo_ref(),
            name: page,
            revision: Some(commit.clone()),
        },
    )
    .await
    {
        Ok(found) => found,
        Err(Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, &path),
    };
    let html = super::markup::render_wiki(&owner, &repo, Some(&found.sha), &found.content)
        .html()
        .to_owned();
    let writes = can_write(&ctx, &viewer, &header).await;
    render(&RevisionPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        title: found.title,
        short: short(&commit),
        html,
        can_write: writes,
        revert_url: format!("{}/_revert/{}", base(&owner, &repo), enc_path(&found.name)),
        history_url: format!("{}/_history/{}", base(&owner, &repo), enc_path(&found.name)),
        page_url: page_url(&owner, &repo, &found.name),
        compare_url: format!(
            "{}/_compare/{}?to={commit}",
            base(&owner, &repo),
            enc_path(&found.name)
        ),
        commit,
        repo: header,
    })
}

async fn revert(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, repo, page)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    #[derive(Deserialize, Default)]
    struct Form {
        #[serde(default)]
        revision: String,
    }
    let Ok(form) = serde_urlencoded::from_bytes::<Form>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("{}/_revert/{}", base(&owner, &repo), enc_path(&page));
    let header = match header_for(&ctx, user.viewer(), &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    match wiki::revert_page(
        &ctx,
        user.actor(),
        RevertPage {
            repo: header.repo_ref(),
            name: page,
            revision: form.revision,
            message: None,
            expected_sha: None,
        },
    )
    .await
    {
        Ok(done) => {
            let what = if done.commit.is_some() {
                "reverted"
            } else {
                "unchanged"
            };
            Redirect::to(&format!(
                "{}?done={what}",
                page_url(&owner, &repo, &done.page.name)
            ))
            .into_response()
        }
        Err(Error::Invalid { .. }) => StatusCode::BAD_REQUEST.into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}

// ---------------------------------------------------------------------------------------------------
// Search (E17.4)

struct HitRow {
    title: String,
    name: String,
    url: String,
    matches: usize,
    lines: Vec<(u64, String)>,
}

#[derive(Template)]
#[template(path = "pages/wiki/search.html")]
struct SearchView {
    shell: Shell,
    repo: RepoHeader,
    query: String,
    rows: Vec<HitRow>,
    error: Option<String>,
    next_url: Option<String>,
    search_url: String,
    back_url: String,
}

#[derive(Default, Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    #[serde(default)]
    cursor: String,
}

async fn search(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, repo)): Path<(String, String)>,
    Query(query): Query<SearchQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &repo, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let text = query.q.trim().to_owned();
    let mut rows = Vec::new();
    let mut error = None;
    let mut next_url = None;
    if !text.is_empty() {
        let request = match query.cursor.parse::<cove_core::Cursor>() {
            Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(20),
            _ => PageRequest::first().with_limit(20),
        };
        match wiki::search_pages(
            &ctx,
            viewer.actor(),
            SearchPages {
                repo: header.repo_ref(),
                query: text.clone(),
                page: request,
            },
        )
        .await
        {
            Ok(found) => {
                rows = found
                    .items
                    .into_iter()
                    .map(|hit| HitRow {
                        url: page_url(&owner, &repo, &hit.name),
                        title: hit.title,
                        matches: hit.matches,
                        lines: hit.lines.into_iter().map(|l| (l.line, l.text)).collect(),
                        name: hit.name,
                    })
                    .collect();
                next_url = found.next_cursor.map(|cursor| {
                    let query =
                        serde_urlencoded::to_string([("q", text.as_str()), ("cursor", cursor.as_str())])
                            .unwrap_or_default();
                    format!("{}/_search?{query}", base(&owner, &repo))
                });
            }
            Err(error_) => match error_ {
                Error::Invalid { .. } => error = Some(i18n::error_message(i18n::current(), &error_)),
                other => return repo_header::failure(&other, &path),
            },
        }
    }
    render(&SearchView {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        query: text,
        rows,
        error,
        next_url,
        search_url: format!("{}/_search", base(&owner, &repo)),
        back_url: base(&owner, &repo),
        repo: header,
    })
}
