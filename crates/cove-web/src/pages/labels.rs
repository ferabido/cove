//! The labels of a repository (E10.12): `/{owner}/{repo}/labels` lists them with their issue counts (a
//! link to the filtered issue list); writers also create, edit and delete them (deleting asks first on a
//! page of its own, so it works without JavaScript). Everyone else only reads.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{self, CreateLabel, Label, LabelRef, UpdateLabel};
use cove_core::{Ctx, LabelId, PageRequest};
use serde::Deserialize;

use super::issue_list::Chip;
use super::label_css;
use super::repo_header::{self, FormErrors, RepoHeader, unprocessable};
use super::shell::Shell;
use crate::i18n::{self, Locale};
use crate::render;

const PAGE_SIZE: u32 = 50;
const MAX_BODY_BYTES: usize = 32 * 1024;
const DEFAULT_COLOR: &str = "#4f8cff";

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/labels", get(list).post(create))
        .route("/{owner}/{repo}/labels/{id}/edit", get(edit_page).post(edit))
        .route(
            "/{owner}/{repo}/labels/{id}/delete",
            get(delete_page).post(delete),
        )
}

struct LabelRowView {
    /// A label of the organization that owns the repository: managed on the organization's page.
    org: bool,
    org_url: String,
    name: String,
    class: String,
    description: String,
    open: i64,
    closed: i64,
    issues_url: String,
    edit_url: String,
    delete_url: String,
}

struct LabelForm {
    id: &'static str,
    action: String,
    submit: String,
    cancel_url: Option<String>,
    name: String,
    description: String,
    color: String,
    exclusive: bool,
    errors: FormErrors,
}

#[derive(Default, Deserialize)]
struct ListQuery {
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    done: String,
}

#[derive(Default)]
struct Fields {
    name: String,
    description: String,
    color: String,
    exclusive: bool,
}

impl Fields {
    fn parse(raw: &[u8]) -> Option<Fields> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(raw).ok()?;
        let mut fields = Fields::default();
        for (key, value) in pairs {
            match key.as_str() {
                "name" => fields.name = value,
                "description" => fields.description = value,
                "color" => fields.color = value,
                "exclusive" => fields.exclusive = value == "1",
                _ => {}
            }
        }
        Some(fields)
    }
}

fn row_view(header: &RepoHeader, label: &Label) -> LabelRowView {
    let query = serde_urlencoded::to_string([("label", label.name.as_str())]).unwrap_or_default();
    let org = label.origin == issues::LabelOrigin::Organization;
    LabelRowView {
        org,
        org_url: format!("/org/{}/labels", header.owner),
        name: label.name.clone(),
        class: label_css::class(&label.color),
        description: label.description.clone(),
        open: i64::try_from(label.open_issues).unwrap_or(i64::MAX),
        closed: i64::try_from(label.closed_issues).unwrap_or(i64::MAX),
        issues_url: header.path(&format!("/issues?{query}")),
        edit_url: if org {
            String::new()
        } else {
            header.path(&format!("/labels/{}/edit", label.id.get()))
        },
        delete_url: if org {
            String::new()
        } else {
            header.path(&format!("/labels/{}/delete", label.id.get()))
        },
    }
}

#[derive(Template)]
#[template(path = "pages/labels/index.html")]
struct IndexPage {
    shell: Shell,
    repo: RepoHeader,
    css: Option<String>,
    done: Option<String>,
    labels: Vec<LabelRowView>,
    next_url: Option<String>,
    form: LabelForm,
}

fn new_form(header: &RepoHeader, fields: Fields, errors: FormErrors) -> LabelForm {
    LabelForm {
        id: "new-label-form",
        action: header.path("/labels"),
        submit: i18n::t("labels.create").into_owned(),
        cancel_url: None,
        name: fields.name,
        description: fields.description,
        color: if fields.color.is_empty() {
            DEFAULT_COLOR.to_owned()
        } else {
            fields.color
        },
        exclusive: fields.exclusive,
        errors,
    }
}

async fn index_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    path: &str,
    cursor: &str,
    done: Option<String>,
    form: LabelForm,
) -> Response {
    let request = match cursor.parse::<cove_core::Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let page = match issues::list_labels(ctx, viewer.actor(), header.repo_ref(), request).await {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, path),
    };
    let css = label_css::stylesheet(page.items.iter().map(|label| label.color.as_str()));
    let next_url = page.next_cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        header.path(&format!("/labels?{query}"))
    });
    let errors_present = form.errors.any();
    let response = render(&IndexPage {
        shell: Shell::new(ctx, viewer, path, "").await,
        labels: page.items.iter().map(|label| row_view(&header, label)).collect(),
        repo: header,
        css,
        done,
        next_url,
        form,
    });
    unprocessable(response, errors_present)
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "labels", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let done = match query.done.as_str() {
        "created" | "updated" | "deleted" => {
            Some(i18n::t(&format!("labels.done_{}", query.done)).into_owned())
        }
        _ => None,
    };
    let form = new_form(&header, Fields::default(), FormErrors::default());
    index_view(&ctx, &viewer, header, &path, &query.cursor, done, form).await
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/labels");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "labels", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let result = issues::create_label(
        &ctx,
        user.actor(),
        CreateLabel {
            repo: header.repo_ref(),
            name: fields.name.clone(),
            color: fields.color.clone(),
            description: fields.description.clone(),
            exclusive: fields.exclusive,
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&header.path("/labels?done=created")).into_response(),
        Err(cove_core::Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(cove_core::Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(Locale::for_request(&headers), &error, "name");
            let form = new_form(&header, fields, errors);
            index_view(&ctx, user.viewer(), header, &path, "", None, form).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Edit

#[derive(Template)]
#[template(path = "pages/labels/edit.html")]
struct EditPage {
    shell: Shell,
    repo: RepoHeader,
    form: LabelForm,
}

async fn edit_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    path: &str,
    id: i64,
    fields: Option<Fields>,
    errors: FormErrors,
) -> Response {
    let fields = match fields {
        Some(fields) => fields,
        None => match issues::get_label(
            ctx,
            viewer.actor(),
            header.repo_ref(),
            LabelRef::Id(LabelId::new(id)),
        )
        .await
        {
            Ok(label) => Fields {
                name: label.name,
                description: label.description,
                color: label.color,
                exclusive: label.exclusive,
            },
            Err(error) => return repo_header::failure(&error, path),
        },
    };
    let form = LabelForm {
        id: "edit-label-form",
        action: header.path(&format!("/labels/{id}/edit")),
        submit: i18n::t("labels.save").into_owned(),
        cancel_url: Some(header.path("/labels")),
        name: fields.name,
        description: fields.description,
        color: fields.color,
        exclusive: fields.exclusive,
        errors,
    };
    let errors_present = form.errors.any();
    unprocessable(
        render(&EditPage {
            shell: Shell::new(ctx, viewer, path, "").await,
            repo: header,
            form,
        }),
        errors_present,
    )
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/labels/{id}/edit");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "labels", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    edit_view(
        &ctx,
        user.viewer(),
        header,
        &path,
        id,
        None,
        FormErrors::default(),
    )
    .await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, id)): Path<(String, String, i64)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/labels/{id}/edit");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "labels", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let result = issues::update_label(
        &ctx,
        user.actor(),
        UpdateLabel {
            repo: header.repo_ref(),
            label: LabelRef::Id(LabelId::new(id)),
            name: Some(fields.name.clone()),
            color: Some(fields.color.clone()),
            description: Some(fields.description.clone()),
            exclusive: Some(fields.exclusive),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&header.path("/labels?done=updated")).into_response(),
        Err(cove_core::Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(cove_core::Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(Locale::for_request(&headers), &error, "name");
            edit_view(&ctx, user.viewer(), header, &path, id, Some(fields), errors).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete

#[derive(Template)]
#[template(path = "pages/issues/confirm.html")]
struct ConfirmPage {
    shell: Shell,
    repo: RepoHeader,
    css: Option<String>,
    heading: String,
    text: String,
    chip: Option<Chip>,
    action: String,
    cancel_url: String,
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/labels/{id}/delete");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "labels", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.can_write {
        return StatusCode::FORBIDDEN.into_response();
    }
    let label = match issues::get_label(
        &ctx,
        user.actor(),
        header.repo_ref(),
        LabelRef::Id(LabelId::new(id)),
    )
    .await
    {
        Ok(label) => label,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let used = i64::try_from(label.open_issues + label.closed_issues).unwrap_or(i64::MAX);
    render(&ConfirmPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        css: label_css::stylesheet([label.color.as_str()]),
        heading: i18n::t("labels.delete_heading").into_owned(),
        text: i18n::tn("labels.delete_text", used),
        chip: Some(Chip {
            class: label_css::class(&label.color),
            name: label.name,
        }),
        action: path,
        cancel_url: header.path("/labels"),
        repo: header,
    })
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, id)): Path<(String, String, i64)>,
) -> Response {
    let path = format!("/{owner}/{name}/labels/{id}/delete");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "labels", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    match issues::delete_label(
        &ctx,
        user.actor(),
        header.repo_ref(),
        LabelRef::Id(LabelId::new(id)),
    )
    .await
    {
        Ok(()) => Redirect::to(&header.path("/labels?done=deleted")).into_response(),
        Err(error) => repo_header::failure(&error, &path),
    }
}
