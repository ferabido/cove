//! The release pages (E15.6): `/{owner}/{repo}/releases` lists the releases and the tags that have none,
//! `/releases/tag/{tag}` shows one, writers create (`/releases/new`), edit and delete them (deleting asks
//! first on a page of its own), upload and remove files (a multipart form that works without JavaScript;
//! the CSRF token is in the query because the body is not read before the check) and let the notes be
//! generated from the merged pull requests and commits. `/releases/download/{tag}/{file}` serves a file
//! (counted), the archives are the routes of [`crate::code_pages`].
//!
//! Releases are user content: titles and notes are escaped or rendered through the Markdown renderer;
//! files are served through [`super::attachments::respond`] (sandboxing policy).

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Multipart, OriginalUri, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::archives::{ArchiveFormat, archive_path};
use cove_core::releases::{
    self, CreateRelease, DeleteRelease, Drafts, GenerateNotes, ListReleases, Release, ReleaseSelector,
    UpdateRelease,
};
use cove_core::{AttachmentId, Ctx, Error, PageRequest, ReleaseId};
use serde::Deserialize;

use super::repo_header::{self, FormErrors, RepoHeader, unprocessable};
use super::shell::Shell;
use crate::code_pages::enc_path;
use crate::i18n;
use crate::render;

const PAGE_SIZE: u32 = 10;
const MAX_BODY_BYTES: usize = 256 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/releases", get(list))
        .route("/{owner}/{repo}/releases/new", get(new_page).post(create))
        .route("/{owner}/{repo}/releases/tag/{*tag}", get(show))
        .route("/{owner}/{repo}/releases/edit/{*tag}", get(edit_page).post(edit))
        .route(
            "/{owner}/{repo}/releases/delete/{*tag}",
            get(delete_page).post(delete),
        )
        .route("/{owner}/{repo}/releases/upload/{id}", post(upload))
        .route("/{owner}/{repo}/releases/remove/{id}/{asset}", post(remove))
        .route("/{owner}/{repo}/releases/download/{*rest}", get(download))
}

// ---------------------------------------------------------------------------------------------------
// Views

struct AssetItem {
    name: String,
    size_text: String,
    downloads: i64,
    url: String,
    remove_url: String,
}

struct ReleaseItem {
    id: i64,
    title: String,
    tag: String,
    tag_url: String,
    commit: Option<String>,
    date_text: String,
    author: Option<String>,
    body_html: String,
    latest: bool,
    prerelease: bool,
    draft: bool,
    assets: Vec<AssetItem>,
    zip_url: String,
    tar_url: String,
    page_url: String,
    edit_url: String,
    delete_url: String,
}

struct TagItem {
    name: String,
    url: String,
    date_text: String,
    zip_url: String,
    make_url: String,
}

fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn item(header: &RepoHeader, release: &Release) -> ReleaseItem {
    let full = format!("{}/{}", header.owner, header.name);
    let date = release.published_at.map_or_else(
        || {
            i18n::tf(
                "releases.created_at",
                "date",
                &i18n::date(release.created_at.as_unix_millis() / 1000),
            )
        },
        |at| {
            i18n::tf(
                "releases.published_at",
                "date",
                &i18n::date(at.as_unix_millis() / 1000),
            )
        },
    );
    let tag = enc_path(&release.tag_name);
    ReleaseItem {
        id: release.id.get(),
        title: release.title.clone(),
        tag: release.tag_name.clone(),
        tag_url: format!("/{full}/src/tag/{tag}"),
        commit: release.commit.as_ref().map(|c| c.chars().take(10).collect()),
        date_text: date,
        author: release.author.as_ref().map(|a| a.name.clone()),
        body_html: super::markup::render(Some(&format!("release:{}", release.id.get())), &release.body)
            .html()
            .to_owned(),
        latest: release.latest,
        prerelease: release.prerelease,
        draft: release.draft,
        assets: release
            .assets
            .iter()
            .map(|a| AssetItem {
                name: a.name.clone(),
                size_text: size_text(a.size),
                downloads: i64::try_from(a.download_count).unwrap_or(i64::MAX),
                url: format!("/{full}/releases/download/{tag}/{}", enc_path(&a.name)),
                remove_url: format!("/{full}/releases/remove/{}/{}", release.id.get(), a.id.get()),
            })
            .collect(),
        zip_url: release.zipball_path(&full),
        tar_url: release.tarball_path(&full),
        page_url: format!("/{full}/releases/tag/{tag}"),
        edit_url: format!("/{full}/releases/edit/{tag}"),
        delete_url: format!("/{full}/releases/delete/{tag}"),
    }
}

async fn header_for(
    ctx: &Ctx,
    viewer: &Viewer,
    owner: &str,
    name: &str,
    path: &str,
) -> Result<RepoHeader, Response> {
    let mut header = repo_header::load(ctx, viewer, owner, name, "releases", path).await?;
    if !header.releases_enabled {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    header.releases_write = releases::can_write_releases(ctx, viewer.actor(), header.repo_ref()).await;
    Ok(header)
}

// ---------------------------------------------------------------------------------------------------
// List

#[derive(Template)]
#[template(path = "pages/releases/index.html")]
struct IndexPage {
    shell: Shell,
    repo: RepoHeader,
    items: Vec<ReleaseItem>,
    tags: Vec<TagItem>,
    done: Option<String>,
    new_url: String,
    next_url: Option<String>,
}

#[derive(Default, Deserialize)]
struct ListQuery {
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    done: String,
}

fn done_text(key: &str) -> Option<String> {
    match key {
        "created" | "updated" | "deleted" | "uploaded" | "removed" => {
            Some(i18n::t(&format!("releases.done_{key}")).into_owned())
        }
        _ => None,
    }
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let first = query.cursor.is_empty();
    let request = match query.cursor.parse::<cove_core::Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let page = match releases::list_releases(
        &ctx,
        viewer.actor(),
        ListReleases {
            repo: header.repo_ref(),
            drafts: Drafts::Include,
            prerelease: None,
            page: request,
        },
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let tags = if first {
        match releases::list_unreleased_tags(
            &ctx,
            viewer.actor(),
            header.repo_ref(),
            PageRequest::first().with_limit(20),
        )
        .await
        {
            Ok(page) => page
                .items
                .into_iter()
                .map(|tag| {
                    let full = format!("{}/{}", header.owner, header.name);
                    TagItem {
                        url: format!("/{full}/src/tag/{}", enc_path(&tag.name)),
                        date_text: tag.commit_time.map(i18n::date).unwrap_or_default(),
                        zip_url: archive_path(&full, &tag.name, ArchiveFormat::Zip),
                        make_url: format!(
                            "/{full}/releases/new?tag={}",
                            serde_urlencoded::to_string([("", tag.name.as_str())])
                                .unwrap_or_default()
                                .trim_start_matches('=')
                        ),
                        name: tag.name,
                    }
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let items = page.items.iter().map(|release| item(&header, release)).collect();
    let next_url = page.next_cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        header.path(&format!("/releases?{query}"))
    });
    render(&IndexPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        new_url: header.path("/releases/new"),
        done: done_text(&query.done),
        repo: header,
        items,
        tags,
        next_url,
    })
}

// ---------------------------------------------------------------------------------------------------
// One release

#[derive(Template)]
#[template(path = "pages/releases/show.html")]
struct ShowPage {
    shell: Shell,
    repo: RepoHeader,
    item: ReleaseItem,
    done: Option<String>,
    error: Option<String>,
    upload_url: String,
    list_url: String,
}

#[derive(Default, Deserialize)]
struct ShowQuery {
    #[serde(default)]
    done: String,
    #[serde(default)]
    error: String,
}

async fn show(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, tag)): Path<(String, String, String)>,
    Query(query): Query<ShowQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match header_for(&ctx, &viewer, &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let release =
        match releases::get_release(&ctx, viewer.actor(), header.repo_ref(), ReleaseSelector::Tag(tag)).await
        {
            Ok(release) => release,
            Err(error) => return repo_header::failure(&error, &path),
        };
    render(&ShowPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        item: item(&header, &release),
        done: done_text(&query.done),
        error: (query.error == "upload").then(|| i18n::t("releases.error_upload").into_owned()),
        upload_url: format!(
            "{}?_csrf={}",
            header.path(&format!("/releases/upload/{}", release.id.get())),
            viewer.csrf().as_str()
        ),
        list_url: header.path("/releases"),
        repo: header,
    })
}

// ---------------------------------------------------------------------------------------------------
// Form

#[derive(Default)]
struct Fields {
    tag_name: String,
    target: String,
    title: String,
    body: String,
    prerelease: bool,
    draft: bool,
    generate: bool,
}

impl Fields {
    fn parse(raw: &[u8]) -> Option<Fields> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(raw).ok()?;
        let mut fields = Fields::default();
        for (key, value) in pairs {
            match key.as_str() {
                "tag_name" => fields.tag_name = value.trim().to_owned(),
                "target" => fields.target = value.trim().to_owned(),
                "title" => fields.title = value,
                "body" => fields.body = value,
                "prerelease" => fields.prerelease = value == "1",
                "draft" => fields.draft = value == "1",
                "generate" => fields.generate = true,
                _ => {}
            }
        }
        Some(fields)
    }
}

#[derive(Template)]
#[template(path = "pages/releases/form.html")]
struct FormPage {
    shell: Shell,
    repo: RepoHeader,
    heading: String,
    action: String,
    submit: String,
    cancel_url: String,
    repo_path: String,
    tag_name: String,
    tag_editable: bool,
    target: String,
    title: String,
    body: String,
    prerelease: bool,
    draft: bool,
    generated: bool,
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
    tag_editable: bool,
    fields: Fields,
    generated: bool,
    errors: FormErrors,
) -> Response {
    let refused = errors.any();
    unprocessable(
        render(&FormPage {
            shell: Shell::new(ctx, viewer, path, "").await,
            cancel_url: header.path("/releases"),
            repo_path: format!("{}/{}", header.owner, header.name),
            repo: header,
            heading,
            action,
            submit,
            tag_name: fields.tag_name,
            tag_editable,
            target: fields.target,
            title: fields.title,
            body: fields.body,
            prerelease: fields.prerelease,
            draft: fields.draft,
            generated,
            errors,
        }),
        refused,
    )
}

#[derive(Default, Deserialize)]
struct NewQuery {
    #[serde(default)]
    tag: String,
}

async fn new_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<NewQuery>,
) -> Response {
    let path = format!("/{owner}/{name}/releases/new");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.releases_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let action = header.path("/releases/new");
    let fields = Fields {
        tag_name: query.tag,
        ..Fields::default()
    };
    form_view(
        &ctx,
        user.viewer(),
        header,
        &path,
        i18n::t("releases.new").into_owned(),
        action,
        i18n::t("releases.publish").into_owned(),
        true,
        fields,
        false,
        FormErrors::default(),
    )
    .await
}

/// Fills the notes of the form from the history; a failure is shown as the general error.
async fn generate(ctx: &Ctx, user: &SignedInUser, header: &RepoHeader, fields: &mut Fields) -> FormErrors {
    match releases::generate_release_notes(
        ctx,
        user.actor(),
        GenerateNotes {
            repo: header.repo_ref(),
            tag_name: fields.tag_name.clone(),
            target: Some(fields.target.clone()).filter(|t| !t.is_empty()),
            previous_tag: None,
        },
    )
    .await
    {
        Ok(notes) => {
            fields.body = notes.body;
            if fields.title.trim().is_empty() {
                fields.title = notes.title;
            }
            FormErrors::default()
        }
        Err(error) => FormErrors::from_error(i18n::current(), &error, "tag_name"),
    }
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(mut fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/releases/new");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let action = header.path("/releases/new");
    let heading = i18n::t("releases.new").into_owned();
    let submit = i18n::t("releases.publish").into_owned();
    if fields.generate {
        let errors = generate(&ctx, &user, &header, &mut fields).await;
        let generated = !errors.any();
        return form_view(
            &ctx,
            user.viewer(),
            header,
            &path,
            heading,
            action,
            submit,
            true,
            fields,
            generated,
            errors,
        )
        .await;
    }
    let result = releases::create_release(
        &ctx,
        user.actor(),
        CreateRelease {
            repo: header.repo_ref(),
            tag_name: fields.tag_name.clone(),
            target: Some(fields.target.clone()).filter(|t| !t.is_empty()),
            title: Some(fields.title.clone()),
            body: Some(fields.body.clone()),
            draft: fields.draft,
            prerelease: fields.prerelease,
        },
    )
    .await;
    match result {
        Ok(release) => Redirect::to(&format!(
            "{}?done=created",
            header.path(&format!("/releases/tag/{}", enc_path(&release.tag_name)))
        ))
        .into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::Conflict { code }) if code == cove_core::codes::RELEASE_EXISTS => {
            let errors =
                FormErrors::from_error(i18n::current(), &Error::invalid("tag_name", code), "tag_name");
            form_view(
                &ctx,
                user.viewer(),
                header,
                &path,
                heading,
                action,
                submit,
                true,
                fields,
                false,
                errors,
            )
            .await
        }
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "tag_name");
            form_view(
                &ctx,
                user.viewer(),
                header,
                &path,
                heading,
                action,
                submit,
                true,
                fields,
                false,
                errors,
            )
            .await
        }
    }
}

async fn load_release(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    tag: String,
    path: &str,
) -> Result<Release, Response> {
    releases::get_release(ctx, viewer.actor(), header.repo_ref(), ReleaseSelector::Tag(tag))
        .await
        .map_err(|error| repo_header::failure(&error, path))
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, tag)): Path<(String, String, String)>,
) -> Response {
    let path = format!("/{owner}/{name}/releases/edit/{tag}");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.releases_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let release = match load_release(&ctx, user.viewer(), &header, tag, &path).await {
        Ok(release) => release,
        Err(response) => return response,
    };
    let fields = Fields {
        tag_name: release.tag_name.clone(),
        target: release.target.clone(),
        title: release.title.clone(),
        body: release.body.clone(),
        prerelease: release.prerelease,
        draft: release.draft,
        generate: false,
    };
    let submit = i18n::t(if release.draft {
        "releases.save_draft"
    } else {
        "releases.save"
    })
    .into_owned();
    let action = header.path(&format!("/releases/edit/{}", enc_path(&release.tag_name)));
    form_view(
        &ctx,
        user.viewer(),
        header,
        &path,
        i18n::t("releases.edit").into_owned(),
        action,
        submit,
        release.draft,
        fields,
        false,
        FormErrors::default(),
    )
    .await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, tag)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(mut fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/releases/edit/{tag}");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let release = match load_release(&ctx, user.viewer(), &header, tag, &path).await {
        Ok(release) => release,
        Err(response) => return response,
    };
    let action = header.path(&format!("/releases/edit/{}", enc_path(&release.tag_name)));
    let heading = i18n::t("releases.edit").into_owned();
    let submit = i18n::t(if release.draft {
        "releases.save_draft"
    } else {
        "releases.save"
    })
    .into_owned();
    if fields.generate {
        let errors = generate(&ctx, &user, &header, &mut fields).await;
        let generated = !errors.any();
        return form_view(
            &ctx,
            user.viewer(),
            header,
            &path,
            heading,
            action,
            submit,
            release.draft,
            fields,
            generated,
            errors,
        )
        .await;
    }
    // A published release keeps its tag (the field is read-only); only a draft may change it.
    let tag_name = if release.draft {
        fields.tag_name.clone()
    } else {
        release.tag_name.clone()
    };
    let result = releases::update_release(
        &ctx,
        user.actor(),
        UpdateRelease {
            repo: header.repo_ref(),
            release: release.id,
            tag_name: Some(tag_name),
            target: Some(fields.target.clone()).filter(|t| !t.is_empty()),
            title: Some(fields.title.clone()),
            body: Some(fields.body.clone()),
            draft: Some(fields.draft),
            prerelease: Some(fields.prerelease),
        },
    )
    .await;
    match result {
        Ok(updated) => Redirect::to(&format!(
            "{}?done=updated",
            header.path(&format!("/releases/tag/{}", enc_path(&updated.tag_name)))
        ))
        .into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "tag_name");
            form_view(
                &ctx,
                user.viewer(),
                header,
                &path,
                heading,
                action,
                submit,
                release.draft,
                fields,
                false,
                errors,
            )
            .await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete

#[derive(Template)]
#[template(path = "pages/releases/delete.html")]
struct DeletePage {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    tag: String,
    action: String,
    cancel_url: String,
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, tag)): Path<(String, String, String)>,
) -> Response {
    let path = format!("/{owner}/{name}/releases/delete/{tag}");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.releases_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let release = match load_release(&ctx, user.viewer(), &header, tag, &path).await {
        Ok(release) => release,
        Err(response) => return response,
    };
    render(&DeletePage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        action: header.path(&format!("/releases/delete/{}", enc_path(&release.tag_name))),
        cancel_url: header.path(&format!("/releases/tag/{}", enc_path(&release.tag_name))),
        title: release.title,
        tag: release.tag_name,
        repo: header,
    })
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, tag)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let delete_tag = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&body)
        .unwrap_or_default()
        .iter()
        .any(|(k, v)| k == "delete_tag" && v == "1");
    let path = format!("/{owner}/{name}/releases/delete/{tag}");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let release = match load_release(&ctx, user.viewer(), &header, tag, &path).await {
        Ok(release) => release,
        Err(response) => return response,
    };
    match releases::delete_release(
        &ctx,
        user.actor(),
        DeleteRelease {
            repo: header.repo_ref(),
            release: release.id,
            delete_tag,
        },
    )
    .await
    {
        Ok(()) => Redirect::to(&header.path("/releases?done=deleted")).into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}

// ---------------------------------------------------------------------------------------------------
// Files

async fn upload(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
    mut multipart: Multipart,
) -> Response {
    let path = format!("/{owner}/{name}/releases/upload/{id}");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let release = match releases::get_release(
        &ctx,
        user.actor(),
        header.repo_ref(),
        ReleaseSelector::Id(ReleaseId::new(id)),
    )
    .await
    {
        Ok(release) => release,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let back = |what: &str| {
        Redirect::to(&format!(
            "{}?{what}",
            header.path(&format!("/releases/tag/{}", enc_path(&release.tag_name)))
        ))
        .into_response()
    };
    let mut field = match multipart.next_field().await {
        Ok(Some(field)) if field.name() == Some("attachment") => field,
        _ => return back("error=upload"),
    };
    let file_name = field.file_name().unwrap_or("file").to_owned();
    let content_type = field.content_type().map(str::to_owned);
    let mut upload = match releases::begin_release_asset(
        &ctx,
        user.actor(),
        header.repo_ref(),
        release.id,
        &file_name,
        content_type,
    )
    .await
    {
        Ok(upload) => upload,
        Err(Error::NotFound) => return StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => return StatusCode::FORBIDDEN.into_response(),
        Err(_) => return back("error=upload"),
    };
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                if upload.write(&chunk).await.is_err() {
                    upload.abort().await;
                    return back("error=upload");
                }
            }
            Ok(None) => break,
            Err(_) => {
                upload.abort().await;
                return back("error=upload");
            }
        }
    }
    match upload.finish().await {
        Ok(_) => back("done=uploaded"),
        Err(_) => back("error=upload"),
    }
}

async fn remove(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id, asset)): Path<(String, String, i64, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/releases/remove/{id}/{asset}");
    let header = match header_for(&ctx, user.viewer(), &owner, &name, &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let release = match releases::get_release(
        &ctx,
        user.actor(),
        header.repo_ref(),
        ReleaseSelector::Id(ReleaseId::new(id)),
    )
    .await
    {
        Ok(release) => release,
        Err(error) => return repo_header::failure(&error, &path),
    };
    match releases::delete_release_asset(
        &ctx,
        user.actor(),
        header.repo_ref(),
        release.id,
        AttachmentId::new(asset),
    )
    .await
    {
        Ok(()) => Redirect::to(&format!(
            "{}?done=removed",
            header.path(&format!("/releases/tag/{}", enc_path(&release.tag_name)))
        ))
        .into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}

/// `/releases/download/{tag}/{file}`: the tag may contain slashes, the file is the last segment.
async fn download(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, rest)): Path<(String, String, String)>,
) -> Response {
    let Some((tag, file)) = rest.rsplit_once('/') else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let release = match releases::get_release(
        &ctx,
        viewer.actor(),
        cove_core::repos::RepoRef::name(owner, name),
        ReleaseSelector::Tag(tag.to_owned()),
    )
    .await
    {
        Ok(release) => release,
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let Some(asset) = release.assets.iter().find(|a| a.name == file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    super::attachments::respond(&ctx, viewer.actor(), &asset.uuid, true, true).await
}
