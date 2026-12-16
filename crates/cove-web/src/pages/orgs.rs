//! Organizations (E05.19): the profile (`/{name}` when the name is an organization), creating one
//! (`/org/new`), the members (`/org/{name}/members`) and the settings (`/org/{name}/settings`: change,
//! delete). Teams are in `teams.rs`. The services (`cove_core::orgs`, `cove_core::teams`) decide who sees
//! and who may change what; a page shows a form to those the service says own the organization.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::orgs::{self, CreateOrganization, OrgRef, OrgVisibility, Organization, UpdateOrganization};
use cove_core::teams::{self, OrganizationMember, OrganizationMemberInput, SetMembershipVisibility};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error};

use super::dashboard::RepoRow;
use super::form::{Fields, ListQuery, MAX_BODY_BYTES, next_link, page_request};
use super::profile::repositories_of;
use super::repo_header::{FormErrors, failure, unprocessable};
use super::shell::{Shell, sign_in_url};
use crate::i18n;
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/org/new", get(new_page).post(create))
        .route("/org/{name}/members", get(members))
        .route("/org/{name}/members/{user}/remove", post(remove_member))
        .route("/org/{name}/members/visibility", post(set_visibility))
        .route("/org/{name}/leave", post(leave))
        .route("/org/{name}/settings", get(settings).post(settings_save))
        .route("/org/{name}/settings/delete", post(delete))
}

/// What `org/header.html` shows. A page struct has a field `org`.
pub(super) struct OrgHeader {
    pub(super) name: String,
    pub(super) display_name: String,
    pub(super) description: String,
    pub(super) website: String,
    pub(super) visibility_label: String,
    pub(super) is_owner: bool,
    /// The tab to mark: `overview`, `members`, `teams`, `labels` or `settings`.
    pub(super) active: &'static str,
}

fn visibility_value(visibility: OrgVisibility) -> &'static str {
    match visibility {
        OrgVisibility::Public => "public",
        OrgVisibility::Limited => "limited",
        OrgVisibility::Private => "private",
    }
}

fn parse_visibility(text: &str) -> OrgVisibility {
    match text {
        "limited" => OrgVisibility::Limited,
        "private" => OrgVisibility::Private,
        _ => OrgVisibility::Public,
    }
}

fn header_of(org: &Organization, viewer: &Viewer, active: &'static str) -> OrgHeader {
    OrgHeader {
        name: org.name.clone(),
        display_name: org.display_name.clone(),
        description: org.description.clone(),
        website: org.website.clone(),
        visibility_label: i18n::t(match org.visibility {
            OrgVisibility::Public => "org.visibility_public",
            OrgVisibility::Limited => "org.visibility_limited",
            OrgVisibility::Private => "org.visibility_private",
        })
        .into_owned(),
        is_owner: org.is_owner && viewer.is_signed_in(),
        active,
    }
}

/// The header of the organization `name`, or the response to give instead.
pub(super) async fn load_header(
    ctx: &Ctx,
    viewer: &Viewer,
    name: &str,
    active: &'static str,
    path: &str,
) -> Result<(OrgHeader, Organization), Response> {
    let org = orgs::get_organization(ctx, viewer.actor(), OrgRef::from(name))
        .await
        .map_err(|error| failure(&error, path))?;
    Ok((header_of(&org, viewer, active), org))
}

/// The header of an organization the viewer owns: 403 for everyone else.
pub(super) async fn owner_header(
    ctx: &Ctx,
    viewer: &Viewer,
    name: &str,
    active: &'static str,
    path: &str,
) -> Result<(OrgHeader, Organization), Response> {
    let (header, org) = load_header(ctx, viewer, name, active, path).await?;
    if !header.is_owner {
        return Err(if viewer.is_signed_in() {
            StatusCode::FORBIDDEN.into_response()
        } else {
            Redirect::to(&sign_in_url(path)).into_response()
        });
    }
    Ok((header, org))
}

fn is_access_error(error: &Error) -> bool {
    matches!(error, Error::NotFound | Error::Forbidden | Error::Unauthenticated)
}

fn parse(body: &Bytes) -> Option<Fields> {
    (body.len() <= MAX_BODY_BYTES)
        .then(|| Fields::parse(body))
        .flatten()
}

// ---------------------------------------------------------------------------------------------------
// Profile

#[derive(Template)]
#[template(path = "pages/orgs/profile.html")]
struct ProfilePage {
    shell: Shell,
    org: OrgHeader,
    repos: Vec<RepoRow>,
    next_url: Option<String>,
}

/// The profile page of the organization `name` (called by the user profile route when the name is none).
pub(super) async fn profile(ctx: &Ctx, viewer: &Viewer, name: &str, cursor: &str, path: &str) -> Response {
    let (header, org) = match load_header(ctx, viewer, name, "overview", path).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let base = format!("/{}", org.name);
    let (repos, next_url) = repositories_of(ctx, viewer, &org.name, cursor, &base).await;
    render(&ProfilePage {
        shell: Shell::new(ctx, viewer, path, "").await,
        org: header,
        repos,
        next_url,
    })
}

// ---------------------------------------------------------------------------------------------------
// Create

#[derive(Template)]
#[template(path = "pages/orgs/new.html")]
struct NewPage {
    shell: Shell,
    errors: FormErrors,
    name: String,
    display_name: String,
    description: String,
    website: String,
    visibility: &'static str,
}

async fn new_view(ctx: &Ctx, user: &SignedInUser, errors: FormErrors, form: Option<&Fields>) -> Response {
    let get = |name: &str| form.map_or(String::new(), |f| f.get(name).to_owned());
    let refused = errors.any();
    unprocessable(
        render(&NewPage {
            shell: Shell::new(ctx, user.viewer(), "/org/new", "dashboard")
                .await
                .narrow(),
            errors,
            name: get("name"),
            display_name: get("display_name"),
            description: get("description"),
            website: get("website"),
            visibility: visibility_value(parse_visibility(&get("visibility"))),
        }),
        refused,
    )
}

async fn new_page(State(ctx): State<Ctx>, user: SignedInUser) -> Response {
    new_view(&ctx, &user, FormErrors::default(), None).await
}

async fn create(State(ctx): State<Ctx>, user: SignedInUser, body: Bytes) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let optional = |name: &str| Some(fields.get(name).to_owned()).filter(|v| !v.is_empty());
    let input = CreateOrganization {
        owner: None,
        name: fields.get("name").to_owned(),
        display_name: optional("display_name"),
        description: optional("description"),
        website: optional("website"),
        visibility: parse_visibility(fields.get("visibility")),
    };
    match orgs::create_organization(&ctx, user.actor(), input).await {
        Ok(org) => Redirect::to(&format!("/{}", org.name)).into_response(),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            new_view(&ctx, &user, errors, Some(&fields)).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Members

struct MemberRow {
    name: String,
    display_name: String,
    is_owner: bool,
    is_public: bool,
    /// The row of the viewer.
    own: bool,
}

fn member_row(member: &OrganizationMember, own: bool) -> MemberRow {
    MemberRow {
        name: member.name.clone(),
        display_name: member.display_name.clone(),
        is_owner: member.is_owner,
        is_public: member.is_public,
        own,
    }
}

#[derive(Template)]
#[template(path = "pages/orgs/members.html")]
struct MembersPage {
    shell: Shell,
    org: OrgHeader,
    saved: bool,
    errors: FormErrors,
    rows: Vec<MemberRow>,
    next_url: Option<String>,
    /// The viewer is a member (they may leave and set their visibility).
    member: bool,
    own_public: bool,
}

async fn members_view(
    ctx: &Ctx,
    viewer: &Viewer,
    name: &str,
    saved: bool,
    cursor: &str,
    errors: FormErrors,
) -> Response {
    let path = format!("/org/{name}/members");
    let (header, org) = match load_header(ctx, viewer, name, "members", &path).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let list =
        match teams::list_organization_members(ctx, viewer.actor(), OrgRef::Id(org.id), page_request(cursor))
            .await
        {
            Ok(list) => list,
            Err(error) => return failure(&error, &path),
        };
    let me = viewer.user_id();
    let rows: Vec<MemberRow> = list
        .items
        .iter()
        .map(|member| member_row(member, me == Some(member.id)))
        .collect();
    let member = rows.iter().any(|row| row.own);
    let own_public = rows.iter().any(|row| row.own && row.is_public);
    let refused = errors.any();
    unprocessable(
        render(&MembersPage {
            shell: Shell::new(ctx, viewer, &path, "").await,
            org: header,
            saved,
            errors,
            rows,
            next_url: next_link(&path, list.next_cursor),
            member,
            own_public,
        }),
        refused,
    )
}

async fn members(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(name): Path<String>,
    Query(query): Query<ListQuery>,
) -> Response {
    members_view(
        &ctx,
        &viewer,
        &name,
        !query.saved.is_empty(),
        &query.cursor,
        FormErrors::default(),
    )
    .await
}

async fn member_result(ctx: &Ctx, user: &SignedInUser, name: &str, result: Result<(), Error>) -> Response {
    match result {
        Ok(()) => Redirect::to(&format!("/org/{name}/members?saved=1")).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/members")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "user");
            members_view(ctx, user.viewer(), name, false, "", errors).await
        }
    }
}

async fn remove_member(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((name, target)): Path<(String, String)>,
) -> Response {
    let input = OrganizationMemberInput {
        org: OrgRef::from(name.as_str()),
        user: UserRef::Name(target),
    };
    let result = teams::remove_organization_member(&ctx, user.actor(), input).await;
    member_result(&ctx, &user, &name, result).await
}

async fn set_visibility(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let input = SetMembershipVisibility {
        org: OrgRef::from(name.as_str()),
        user: None,
        public: fields.on("public"),
    };
    let result = teams::set_membership_visibility(&ctx, user.actor(), input).await;
    member_result(&ctx, &user, &name, result).await
}

async fn leave(State(ctx): State<Ctx>, user: SignedInUser, Path(name): Path<String>) -> Response {
    match teams::leave_organization(&ctx, user.actor(), OrgRef::from(name.as_str())).await {
        Ok(()) => Redirect::to("/").into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/members")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "user");
            members_view(&ctx, user.viewer(), &name, false, "", errors).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Settings

#[derive(Template)]
#[template(path = "pages/orgs/settings.html")]
struct SettingsPage {
    shell: Shell,
    org: OrgHeader,
    saved: bool,
    errors: FormErrors,
    name: String,
    display_name: String,
    description: String,
    website: String,
    visibility: &'static str,
    delete_error: Option<String>,
}

async fn settings_view(
    ctx: &Ctx,
    viewer: &Viewer,
    name: &str,
    saved: bool,
    errors: FormErrors,
    form: Option<&Fields>,
    delete_error: Option<String>,
) -> Response {
    let path = format!("/org/{name}/settings");
    let (header, org) = match owner_header(ctx, viewer, name, "settings", &path).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let pick =
        |field: &str, current: &str| form.map_or_else(|| current.to_owned(), |f| f.get(field).to_owned());
    let refused = errors.any() || delete_error.is_some();
    unprocessable(
        render(&SettingsPage {
            shell: Shell::new(ctx, viewer, &path, "").await,
            org: header,
            saved,
            errors,
            name: pick("name", &org.name),
            display_name: pick("display_name", &org.display_name),
            description: pick("description", &org.description),
            website: pick("website", &org.website),
            visibility: match form {
                Some(f) => visibility_value(parse_visibility(f.get("visibility"))),
                None => visibility_value(org.visibility),
            },
            delete_error,
        }),
        refused,
    )
}

async fn settings(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path(name): Path<String>,
    Query(query): Query<ListQuery>,
) -> Response {
    settings_view(
        &ctx,
        &viewer,
        &name,
        !query.saved.is_empty(),
        FormErrors::default(),
        None,
        None,
    )
    .await
}

async fn settings_save(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let mut update = UpdateOrganization::of(name.as_str());
    update.name = Some(fields.get("name").to_owned());
    update.display_name = Some(fields.get("display_name").to_owned());
    update.description = Some(fields.get("description").to_owned());
    update.website = Some(fields.get("website").to_owned());
    update.visibility = Some(parse_visibility(fields.get("visibility")));
    match orgs::update_organization(&ctx, user.actor(), update).await {
        Ok(org) => Redirect::to(&format!("/org/{}/settings?saved=1", org.name)).into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/settings")),
        Err(error) => {
            let errors = FormErrors::from_error(i18n::current(), &error, "name");
            settings_view(&ctx, user.viewer(), &name, false, errors, Some(&fields), None).await
        }
    }
}

async fn delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let Some(fields) = parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Typing the name is the confirmation the page asks for; the service decides who may delete.
    let result = if fields.get("confirm") == name {
        orgs::delete_organization(&ctx, user.actor(), OrgRef::from(name.as_str())).await
    } else {
        Err(Error::invalid("confirm", cove_core::codes::INCORRECT))
    };
    match result {
        Ok(()) => Redirect::to("/").into_response(),
        Err(error) if is_access_error(&error) => failure(&error, &format!("/org/{name}/settings")),
        Err(error) => {
            let text = i18n::error_message(i18n::current(), &error);
            settings_view(
                &ctx,
                user.viewer(),
                &name,
                false,
                FormErrors::default(),
                None,
                Some(text),
            )
            .await
        }
    }
}
