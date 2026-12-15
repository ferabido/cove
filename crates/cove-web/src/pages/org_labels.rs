//! The labels of an organization (E10.21): `/org/{name}/labels` lists them with their issue counts across
//! its repositories; its owners also create, edit and delete them (deleting asks first on a page of its
//! own, so it works without JavaScript). Everyone who sees the organization reads. The repositories of
//! the organization show these labels next to their own (`labels.rs`).

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{self, CreateOrgLabel, Label, LabelRef, UpdateOrgLabel};
use cove_core::orgs::{self, OrgRef, Organization};
use cove_core::{Ctx, Error, LabelId, PageRequest};
use serde::Deserialize;

use super::label_css;
use super::repo_header::FormErrors;
use super::shell::Shell;
use crate::i18n::{self, Locale};
use crate::render;

const PAGE_SIZE: u32 = 50;
const MAX_BODY_BYTES: usize = 32 * 1024;
const DEFAULT_COLOR: &str = "#4f8cff";

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/org/{name}/labels", get(list).post(create))
        .route("/org/{name}/labels/{id}/edit", get(edit_page).post(edit))
        .route("/org/{name}/labels/{id}/delete", get(delete_page).post(delete))
}

struct Row {
    name: String,
    class: String,
    description: String,
    open: i64,
    closed: i64,
    edit_url: String,
    delete_url: String,
}

struct Form {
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

fn failure(error: &Error) -> Response {
    match error {
        Error::NotFound => StatusCode::NOT_FOUND.into_response(),
        Error::Forbidden => StatusCode::FORBIDDEN.into_response(),
        Error::Unauthenticated => StatusCode::UNAUTHORIZED.into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn organization(ctx: &Ctx, viewer: &Viewer, name: &str) -> Result<Organization, Response> {
    orgs::get_organization(ctx, viewer.actor(), OrgRef::Name(name.to_owned()))
        .await
        .map_err(|error| failure(&error))
}

fn base(org: &Organization) -> String {
    format!("/org/{}/labels", org.name)
}

fn new_form(org: &Organization, fields: Fields, errors: FormErrors) -> Form {
    Form {
        id: "new-label-form",
        action: base(org),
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

#[derive(Template)]
#[template(path = "pages/labels/org.html")]
struct IndexPage {
    shell: Shell,
    org_name: String,
    css: Option<String>,
    done: Option<String>,
    can_manage: bool,
    labels: Vec<Row>,
    next_url: Option<String>,
    form: Form,
}

async fn index_view(
    ctx: &Ctx,
    viewer: &Viewer,
    org: Organization,
    path: &str,
    cursor: &str,
    done: Option<String>,
    form: Form,
) -> Response {
    let request = match cursor.parse::<cove_core::Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let page = match issues::list_org_labels(ctx, viewer.actor(), OrgRef::Id(org.id), request).await {
        Ok(page) => page,
        Err(error) => return failure(&error),
    };
    let css = label_css::stylesheet(page.items.iter().map(|label| label.color.as_str()));
    let next_url = page.next_cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("{}?{query}", base(&org))
    });
    let labels = page
        .items
        .iter()
        .map(|label| Row {
            name: label.name.clone(),
            class: label_css::class(&label.color),
            description: label.description.clone(),
            open: i64::try_from(label.open_issues).unwrap_or(i64::MAX),
            closed: i64::try_from(label.closed_issues).unwrap_or(i64::MAX),
            edit_url: format!("{}/{}/edit", base(&org), label.id.get()),
            delete_url: format!("{}/{}/delete", base(&org), label.id.get()),
        })
        .collect();
    let errors_present = form.errors.any();
    let response = render(&IndexPage {
        shell: Shell::new(ctx, viewer, path, "").await,
        org_name: org.name.clone(),
        css,
        done,
        can_manage: org.is_owner,
        labels,
        next_url,
        form,
    });
    if errors_present {
        (StatusCode::UNPROCESSABLE_ENTITY, response).into_response()
    } else {
        response
    }
}

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(name): Path<String>,
    Query(query): Query<ListQuery>,
) -> Response {
    let path = format!("/org/{name}/labels");
    let org = match organization(&ctx, &viewer, &name).await {
        Ok(org) => org,
        Err(response) => return response,
    };
    let done = match query.done.as_str() {
        "created" | "updated" | "deleted" => {
            Some(i18n::t(&format!("labels.done_{}", query.done)).into_owned())
        }
        _ => None,
    };
    let form = new_form(&org, Fields::default(), FormErrors::default());
    index_view(&ctx, &viewer, org, &path, &query.cursor, done, form).await
}

async fn create(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/org/{name}/labels");
    let org = match organization(&ctx, user.viewer(), &name).await {
        Ok(org) => org,
        Err(response) => return response,
    };
    let result = issues::create_org_label(
        &ctx,
        user.actor(),
        CreateOrgLabel {
            org: OrgRef::Id(org.id),
            name: fields.name.clone(),
            color: fields.color.clone(),
            description: fields.description.clone(),
            exclusive: fields.exclusive,
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("{}?done=created", base(&org))).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(Locale::for_request(&headers), &error, "name");
            let form = new_form(&org, fields, errors);
            index_view(&ctx, user.viewer(), org, &path, "", None, form).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Edit

#[derive(Template)]
#[template(path = "pages/labels/org_edit.html")]
struct EditPage {
    shell: Shell,
    org_name: String,
    form: Form,
}

async fn get_label(ctx: &Ctx, viewer: &Viewer, org: &Organization, id: i64) -> Result<Label, Response> {
    issues::get_org_label(
        ctx,
        viewer.actor(),
        OrgRef::Id(org.id),
        LabelRef::Organization {
            organization_label: LabelId::new(id),
        },
    )
    .await
    .map_err(|error| failure(&error))
}

async fn edit_view(
    ctx: &Ctx,
    viewer: &Viewer,
    org: Organization,
    path: &str,
    id: i64,
    fields: Option<Fields>,
    errors: FormErrors,
) -> Response {
    let fields = match fields {
        Some(fields) => fields,
        None => match get_label(ctx, viewer, &org, id).await {
            Ok(label) => Fields {
                name: label.name,
                description: label.description,
                color: label.color,
                exclusive: label.exclusive,
            },
            Err(response) => return response,
        },
    };
    let form = Form {
        id: "edit-label-form",
        action: format!("{}/{id}/edit", base(&org)),
        submit: i18n::t("labels.save").into_owned(),
        cancel_url: Some(base(&org)),
        name: fields.name,
        description: fields.description,
        color: fields.color,
        exclusive: fields.exclusive,
        errors,
    };
    let errors_present = form.errors.any();
    let response = render(&EditPage {
        shell: Shell::new(ctx, viewer, path, "").await,
        org_name: org.name,
        form,
    });
    if errors_present {
        (StatusCode::UNPROCESSABLE_ENTITY, response).into_response()
    } else {
        response
    }
}

/// The edit and delete pages are for owners: `403` for everybody else, also on `GET`.
fn owners_only(org: &Organization) -> Result<(), Response> {
    if org.is_owner {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN.into_response())
    }
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, id)): Path<(String, i64)>,
) -> Response {
    let path = format!("/org/{name}/labels/{id}/edit");
    let org = match organization(&ctx, user.viewer(), &name).await {
        Ok(org) => org,
        Err(response) => return response,
    };
    if let Err(response) = owners_only(&org) {
        return response;
    }
    edit_view(&ctx, user.viewer(), org, &path, id, None, FormErrors::default()).await
}

async fn edit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((name, id)): Path<(String, i64)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/org/{name}/labels/{id}/edit");
    let org = match organization(&ctx, user.viewer(), &name).await {
        Ok(org) => org,
        Err(response) => return response,
    };
    let result = issues::update_org_label(
        &ctx,
        user.actor(),
        UpdateOrgLabel {
            org: OrgRef::Id(org.id),
            label: LabelRef::Organization {
                organization_label: LabelId::new(id),
            },
            name: Some(fields.name.clone()),
            color: Some(fields.color.clone()),
            description: Some(fields.description.clone()),
            exclusive: Some(fields.exclusive),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("{}?done=updated", base(&org))).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(Locale::for_request(&headers), &error, "name");
            edit_view(&ctx, user.viewer(), org, &path, id, Some(fields), errors).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete

#[derive(Template)]
#[template(path = "pages/labels/org_confirm.html")]
struct ConfirmPage {
    shell: Shell,
    org_name: String,
    css: Option<String>,
    heading: String,
    text: String,
    class: String,
    name: String,
    action: String,
    cancel_url: String,
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, id)): Path<(String, i64)>,
) -> Response {
    let path = format!("/org/{name}/labels/{id}/delete");
    let org = match organization(&ctx, user.viewer(), &name).await {
        Ok(org) => org,
        Err(response) => return response,
    };
    if let Err(response) = owners_only(&org) {
        return response;
    }
    let label = match get_label(&ctx, user.viewer(), &org, id).await {
        Ok(label) => label,
        Err(response) => return response,
    };
    let used = i64::try_from(label.open_issues + label.closed_issues).unwrap_or(i64::MAX);
    render(&ConfirmPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        org_name: org.name.clone(),
        css: label_css::stylesheet([label.color.as_str()]),
        heading: i18n::t("labels.delete_heading").into_owned(),
        text: i18n::tn("labels.delete_text", used),
        class: label_css::class(&label.color),
        name: label.name,
        action: path,
        cancel_url: base(&org),
    })
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, id)): Path<(String, i64)>,
) -> Response {
    let org = match organization(&ctx, user.viewer(), &name).await {
        Ok(org) => org,
        Err(response) => return response,
    };
    match issues::delete_org_label(
        &ctx,
        user.actor(),
        OrgRef::Id(org.id),
        LabelRef::Organization {
            organization_label: LabelId::new(id),
        },
    )
    .await
    {
        Ok(()) => Redirect::to(&format!("{}?done=deleted", base(&org))).into_response(),
        Err(error) => failure(&error),
    }
}
