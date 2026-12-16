//! The branch and tag pages (E07.25): `/{owner}/{repo}/branches` and `/{owner}/{repo}/tags`.
//!
//! - **Branches** come from `code::list_branches` with ahead/behind against the default branch (one shared
//!   walk per page), in the service's name order, 50 a page, with the keyset cursor. The default branch is
//!   shown on top of the first page (when it matches the filter) with its last commit and is left out of the
//!   list. A page splits its branches into **active** and **stale**: a branch is stale when its tip commit is
//!   older than [`STALE_DAYS`] days (committer time, against the clock of the server). The split is per page
//!   (the names, not the dates, are the cursor), so a long list shows both groups on each page.
//! - **Tags** come from `code::list_tags` (the message and tagger of an annotated tag included, the message cut
//!   at 2 KiB), also by name with a cursor.
//! - **Search** is the `q` field of a GET form (a substring of the name, the service's rule).
//! - **Create** (`POST /branches`, `POST /tags`) and **delete** are plain forms with the CSRF field, for those
//!   who write to the repository (`RepoHeader::can_write`; the services decide again). A failed create shows
//!   the form again with the error (422). Delete asks first on a page of its own (`GET .../delete?name=..`,
//!   works without script); the branch's confirmation carries the tip that was shown, so a branch that moved
//!   meanwhile is not deleted (`reference_changed`). The default branch has no delete button.
//! - The lists change with every push, so these pages have no `ETag`.

use std::time::{SystemTime, UNIX_EPOCH};

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::code::{self, GetCommit, ListBranches, ListTags};
use cove_core::code_write::{self, CreateBranch, CreateTag, DeleteBranch, DeleteTag};
use cove_core::{Ctx, Cursor, Error, PageRequest};
use serde::Deserialize;

use super::{RefKind, enc_path, request_uri, src_link};
use crate::i18n;
use crate::pages::repo_header::{self, FormErrors, RepoHeader, unprocessable};
use crate::pages::shell::Shell;
use crate::render;

/// Names per page.
const PAGE_SIZE: u32 = 50;
/// A branch whose tip is older than this many days is stale.
pub(crate) const STALE_DAYS: i64 = 90;
const MAX_QUERY: usize = 128;
const MAX_BODY_BYTES: usize = 64 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/branches", get(branches).post(create_branch))
        .route(
            "/{owner}/{repo}/branches/delete",
            get(delete_branch_page).post(delete_branch),
        )
        .route("/{owner}/{repo}/tags", get(tags).post(create_tag))
        .route(
            "/{owner}/{repo}/tags/delete",
            get(delete_tag_page).post(delete_tag),
        )
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Whether a tip committed at `time` is stale at `now`. A commit without a date is not.
pub(crate) fn is_stale(time: Option<i64>, now: i64) -> bool {
    time.is_some_and(|t| now.saturating_sub(t) > STALE_DAYS * 86_400)
}

#[derive(Default, Deserialize)]
struct ListQuery {
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    q: String,
    /// `created` or `deleted`: what just happened (shown once).
    #[serde(default)]
    done: String,
}

#[derive(Default, Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    name: String,
}

/// What a create form posts (and what it shows again after an error).
#[derive(Default)]
struct Fields {
    name: String,
    /// The branch's start or the tag's target.
    from: String,
    message: String,
    /// The confirmation of a delete: the tip that was shown.
    expected: String,
}

impl Fields {
    fn parse(raw: &[u8]) -> Option<Fields> {
        let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(raw).ok()?;
        let mut fields = Fields::default();
        for (key, value) in pairs {
            match key.as_str() {
                "name" => fields.name = value.trim().to_owned(),
                "from" => fields.from = value.trim().to_owned(),
                "message" => fields.message = value,
                "expected" => fields.expected = value.trim().to_owned(),
                _ => {}
            }
        }
        Some(fields)
    }
}

/// The create form as the template shows it.
struct CreateForm {
    action: String,
    name: String,
    from: String,
    message: String,
    errors: FormErrors,
}

impl CreateForm {
    fn new(header: &RepoHeader, route: &str, fields: Fields, errors: FormErrors) -> CreateForm {
        CreateForm {
            action: header.path(&format!("/{route}")),
            name: fields.name,
            from: if fields.from.is_empty() {
                header.default_branch.clone()
            } else {
                fields.from
            },
            message: fields.message,
            errors,
        }
    }
}

fn request(cursor: &str) -> PageRequest {
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

fn list_link(header: &RepoHeader, route: &str, query: &str, cursor: Option<&str>) -> String {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if !query.is_empty() {
        pairs.push(("q", query));
    }
    if let Some(cursor) = cursor {
        pairs.push(("cursor", cursor));
    }
    let base = header.path(&format!("/{route}"));
    if pairs.is_empty() {
        return base;
    }
    format!(
        "{base}?{}",
        serde_urlencoded::to_string(pairs).unwrap_or_default()
    )
}

fn done_text(kind: &str, done: &str) -> Option<String> {
    match done {
        "created" | "deleted" => Some(i18n::t(&format!("{kind}.done_{done}")).into_owned()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------
// Branches

struct BranchRow {
    name: String,
    url: String,
    history_url: String,
    compare_url: Option<String>,
    delete_url: Option<String>,
    summary: String,
    commit_url: String,
    author: String,
    when: String,
    when_title: String,
    is_default: bool,
    /// `(ahead, behind)` against the default branch.
    divergence: Option<(u64, u64)>,
}

#[derive(Template)]
#[template(path = "pages/code/branches.html")]
struct BranchesPage {
    shell: Shell,
    repo: RepoHeader,
    active_tab: &'static str,
    done: Option<String>,
    default: Option<BranchRow>,
    active: Vec<BranchRow>,
    stale: Vec<BranchRow>,
    stale_days: i64,
    query: String,
    filtered: bool,
    reset_url: String,
    next_url: Option<String>,
    can_write: bool,
    form: CreateForm,
    error: Option<String>,
}

/// The facts of a branch a row shows.
struct BranchFacts<'a> {
    name: &'a str,
    commit: &'a str,
    time: Option<i64>,
    summary: &'a str,
    author: &'a str,
    is_default: bool,
    divergence: Option<(u64, u64)>,
}

fn branch_row(header: &RepoHeader, facts: &BranchFacts<'_>, can_delete: bool) -> BranchRow {
    let name = facts.name;
    BranchRow {
        name: name.to_owned(),
        url: src_link(&header.owner, &header.name, RefKind::Branch, name, ""),
        history_url: format!(
            "/{}/{}/commits/branch/{}",
            header.owner,
            header.name,
            enc_path(name)
        ),
        compare_url: (!facts.is_default).then(|| {
            format!(
                "/{}/{}/compare/{}...{}",
                header.owner,
                header.name,
                enc_path(&header.default_branch),
                enc_path(name)
            )
        }),
        delete_url: (can_delete && !facts.is_default).then(|| {
            let query = serde_urlencoded::to_string([("name", name)]).unwrap_or_default();
            header.path(&format!("/branches/delete?{query}"))
        }),
        summary: facts.summary.to_owned(),
        commit_url: format!("/{}/{}/commit/{}", header.owner, header.name, facts.commit),
        author: facts.author.to_owned(),
        when: facts.time.map(i18n::ago).unwrap_or_default(),
        when_title: facts.time.map(i18n::datetime).unwrap_or_default(),
        is_default: facts.is_default,
        divergence: facts.divergence,
    }
}

async fn branches(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let done = done_text("branches", &query.done);
    let form = CreateForm::new(&header, "branches", Fields::default(), FormErrors::default());
    branches_view(&ctx, &viewer, header, &uri, &query.cursor, &query.q, done, form).await
}

#[allow(clippy::too_many_arguments, reason = "the pieces of one page")]
async fn branches_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    uri: &str,
    cursor: &str,
    q: &str,
    done: Option<String>,
    form: CreateForm,
) -> Response {
    let q: String = q.trim().chars().take(MAX_QUERY).collect();
    let first_page = cursor.is_empty();
    let found = code::list_branches(
        ctx,
        viewer.actor(),
        ListBranches {
            repo: header.repo_ref(),
            query: (!q.is_empty()).then(|| q.clone()),
            divergence: true,
            page: request(cursor),
        },
    )
    .await;
    let mut error = None;
    let (items, next) = match found {
        Ok(page) => (page.items, page.next_cursor),
        Err(Error::Invalid { .. }) => {
            error = Some(i18n::t("history.bad_cursor").into_owned());
            (Vec::new(), None)
        }
        Err(Error::DeadlineExceeded) => {
            error = Some(i18n::t("history.too_slow").into_owned());
            (Vec::new(), None)
        }
        Err(other) => return repo_header::failure(&other, uri),
    };
    let now = now();
    let can_write = header.can_write && !header.archived;
    let mut active = Vec::new();
    let mut stale = Vec::new();
    for branch in &items {
        if branch.is_default {
            continue;
        }
        let row = branch_row(
            &header,
            &BranchFacts {
                name: &branch.name,
                commit: &branch.commit,
                time: branch.commit_time,
                summary: &branch.summary,
                author: &branch.author,
                is_default: false,
                divergence: branch.divergence.map(|d| (d.ahead, d.behind)),
            },
            can_write,
        );
        if is_stale(branch.commit_time, now) {
            stale.push(row);
        } else {
            active.push(row);
        }
    }
    let default = if first_page && (q.is_empty() || header.default_branch.contains(&q)) {
        default_row(ctx, viewer, &header).await
    } else {
        None
    };
    let status_error = error.is_some();
    let page = BranchesPage {
        shell: Shell::new(ctx, viewer, uri, "").await,
        active_tab: "branches",
        done,
        default,
        active,
        stale,
        stale_days: STALE_DAYS,
        filtered: !q.is_empty(),
        reset_url: header.path("/branches"),
        next_url: next.map(|c| list_link(&header, "branches", &q, Some(c.as_str()))),
        query: q,
        can_write,
        error,
        form,
        repo: header,
    };
    let refused = page.form.errors.any() || status_error;
    unprocessable(render(&page), refused)
}

/// The default branch with its last commit, for the top of the first page.
async fn default_row(ctx: &Ctx, viewer: &Viewer, header: &RepoHeader) -> Option<BranchRow> {
    let details = code::get_commit(
        ctx,
        viewer.actor(),
        GetCommit {
            repo: header.repo_ref(),
            rev: Some(format!("refs/heads/{}", header.default_branch)),
            containing: false,
        },
    )
    .await
    .ok()?;
    let commit = details.commit;
    Some(branch_row(
        header,
        &BranchFacts {
            name: &header.default_branch,
            commit: &commit.id,
            time: commit.committer.time,
            summary: &commit.summary,
            author: &commit.author.name,
            is_default: true,
            divergence: None,
        },
        false,
    ))
}

async fn create_branch(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/branches");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "code", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let result = code_write::create_branch(
        &ctx,
        user.actor(),
        CreateBranch {
            repo: header.repo_ref(),
            name: fields.name.clone(),
            start: (!fields.from.is_empty()).then(|| fields.from.clone()),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&header.path("/branches?done=created")).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = form_errors(&error);
            let form = CreateForm::new(&header, "branches", fields, errors);
            branches_view(&ctx, user.viewer(), header, &path, "", "", None, form).await
        }
    }
}

/// The texts of a refused form. The page's field `from` is what the services call `start` (branch) or
/// `target` (tag).
fn form_errors(error: &Error) -> FormErrors {
    let locale = i18n::current();
    match error {
        Error::Invalid { fields } => {
            let mapped: Vec<cove_core::FieldError> = fields
                .iter()
                .map(|f| {
                    let field: std::borrow::Cow<'static, str> = match f.field.as_ref() {
                        "start" | "target" => "from".into(),
                        other => other.to_owned().into(),
                    };
                    cove_core::FieldError::new(field, f.code)
                })
                .collect();
            FormErrors::from_error(locale, &Error::Invalid { fields: mapped }, "name")
        }
        other => FormErrors::from_error(locale, other, "name"),
    }
}

// ---------------------------------------------------------------------------------------------------
// Tags

struct TagRow {
    name: String,
    url: String,
    history_url: String,
    delete_url: Option<String>,
    commit: String,
    commit_url: String,
    tree_url: String,
    summary: String,
    annotated: bool,
    message: Option<String>,
    truncated: bool,
    tagger: Option<String>,
    when: String,
    when_title: String,
}

#[derive(Template)]
#[template(path = "pages/code/tags.html")]
struct TagsPage {
    shell: Shell,
    repo: RepoHeader,
    active_tab: &'static str,
    done: Option<String>,
    tags: Vec<TagRow>,
    query: String,
    filtered: bool,
    reset_url: String,
    next_url: Option<String>,
    can_write: bool,
    form: CreateForm,
    error: Option<String>,
}

fn tag_row(header: &RepoHeader, tag: &code::Tag, can_delete: bool) -> TagRow {
    // The date of an annotated tag is when it was tagged, else the commit's.
    let (tagger, time, message, truncated) = match &tag.annotation {
        Some(note) => (
            note.tagger.clone(),
            note.tagger_time.or(tag.commit_time),
            Some(note.message.clone()).filter(|m| !m.is_empty()),
            note.truncated,
        ),
        None => (None, tag.commit_time, None, false),
    };
    TagRow {
        name: tag.name.clone(),
        url: src_link(&header.owner, &header.name, RefKind::Tag, &tag.name, ""),
        history_url: format!(
            "/{}/{}/commits/tag/{}",
            header.owner,
            header.name,
            enc_path(&tag.name)
        ),
        delete_url: can_delete.then(|| {
            let query = serde_urlencoded::to_string([("name", tag.name.as_str())]).unwrap_or_default();
            header.path(&format!("/tags/delete?{query}"))
        }),
        commit: tag.commit.chars().take(8).collect(),
        commit_url: format!("/{}/{}/commit/{}", header.owner, header.name, tag.commit),
        tree_url: src_link(&header.owner, &header.name, RefKind::Commit, &tag.commit, ""),
        summary: tag.summary.clone(),
        annotated: tag.annotation.is_some(),
        message,
        truncated,
        tagger,
        when: time.map(i18n::ago).unwrap_or_default(),
        when_title: time.map(i18n::datetime).unwrap_or_default(),
    }
}

async fn tags(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let done = done_text("tags", &query.done);
    let form = CreateForm::new(&header, "tags", Fields::default(), FormErrors::default());
    tags_view(&ctx, &viewer, header, &uri, &query.cursor, &query.q, done, form).await
}

#[allow(clippy::too_many_arguments, reason = "the pieces of one page")]
async fn tags_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    uri: &str,
    cursor: &str,
    q: &str,
    done: Option<String>,
    form: CreateForm,
) -> Response {
    let q: String = q.trim().chars().take(MAX_QUERY).collect();
    let found = code::list_tags(
        ctx,
        viewer.actor(),
        ListTags {
            repo: header.repo_ref(),
            query: (!q.is_empty()).then(|| q.clone()),
            divergence: false,
            page: request(cursor),
        },
    )
    .await;
    let mut error = None;
    let (items, next) = match found {
        Ok(page) => (page.items, page.next_cursor),
        Err(Error::Invalid { .. }) => {
            error = Some(i18n::t("history.bad_cursor").into_owned());
            (Vec::new(), None)
        }
        Err(Error::DeadlineExceeded) => {
            error = Some(i18n::t("history.too_slow").into_owned());
            (Vec::new(), None)
        }
        Err(other) => return repo_header::failure(&other, uri),
    };
    let can_write = header.can_write && !header.archived;
    let status_error = error.is_some();
    let page = TagsPage {
        shell: Shell::new(ctx, viewer, uri, "").await,
        active_tab: "tags",
        done,
        tags: items.iter().map(|t| tag_row(&header, t, can_write)).collect(),
        filtered: !q.is_empty(),
        reset_url: header.path("/tags"),
        next_url: next.map(|c| list_link(&header, "tags", &q, Some(c.as_str()))),
        query: q,
        can_write,
        error,
        form,
        repo: header,
    };
    let refused = page.form.errors.any() || status_error;
    unprocessable(render(&page), refused)
}

async fn create_tag(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/tags");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "code", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let result = code_write::create_tag(
        &ctx,
        user.actor(),
        CreateTag {
            repo: header.repo_ref(),
            name: fields.name.clone(),
            target: (!fields.from.is_empty()).then(|| fields.from.clone()),
            message: (!fields.message.trim().is_empty()).then(|| fields.message.clone()),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&header.path("/tags?done=created")).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(error) => {
            let errors = form_errors(&error);
            let form = CreateForm::new(&header, "tags", fields, errors);
            tags_view(&ctx, user.viewer(), header, &path, "", "", None, form).await
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete (branches and tags)

#[derive(Template)]
#[template(path = "pages/code/ref_delete.html")]
struct DeletePage {
    shell: Shell,
    repo: RepoHeader,
    heading: String,
    text: String,
    action: String,
    cancel_url: String,
    name: String,
    expected: String,
    confirm: String,
    cancel: String,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Branch,
    Tag,
}

impl Kind {
    fn route(self) -> &'static str {
        match self {
            Kind::Branch => "branches",
            Kind::Tag => "tags",
        }
    }
}

#[allow(clippy::too_many_arguments, reason = "the pieces of one page")]
/// The confirmation page: it names the reference and, for a branch, carries the tip it shows.
async fn delete_view(
    ctx: &Ctx,
    user: &SignedInUser,
    header: RepoHeader,
    kind: Kind,
    name: &str,
    expected: Option<String>,
    error: Option<String>,
    path: &str,
) -> Response {
    let prefix = match kind {
        Kind::Branch => "refs/heads/",
        Kind::Tag => "refs/tags/",
    };
    let tip = match code::resolve_revision(
        ctx,
        user.actor(),
        header.repo_ref(),
        Some(&format!("{prefix}{name}")),
    )
    .await
    {
        Ok(revision) => revision.commit,
        Err(Error::Invalid { .. }) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return repo_header::failure(&error, path),
    };
    let route = kind.route();
    let key = if kind == Kind::Branch { "branches" } else { "tags" };
    let page = DeletePage {
        shell: Shell::new(ctx, user.viewer(), path, "").await,
        heading: i18n::tf(&format!("{key}.delete_heading"), "name", name),
        text: i18n::tf(&format!("{key}.delete_text"), "name", name),
        action: header.path(&format!("/{route}/delete")),
        cancel_url: header.path(&format!("/{route}")),
        name: name.to_owned(),
        // A branch is only deleted while it still is where this page saw it.
        expected: if kind == Kind::Branch {
            expected.unwrap_or(tip)
        } else {
            String::new()
        },
        confirm: i18n::t(&format!("{key}.delete_confirm")).into_owned(),
        cancel: i18n::t("branches.cancel").into_owned(),
        error,
        repo: header,
    };
    let refused = page.error.is_some();
    unprocessable(render(&page), refused)
}

async fn delete_page(
    ctx: Ctx,
    user: SignedInUser,
    owner: String,
    name: String,
    query: DeleteQuery,
    kind: Kind,
) -> Response {
    let path = format!("/{owner}/{name}/{}/delete", kind.route());
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "code", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if !header.can_write || header.archived {
        return StatusCode::FORBIDDEN.into_response();
    }
    if query.name.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    delete_view(&ctx, &user, header, kind, &query.name, None, None, &path).await
}

async fn delete_branch_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    delete_page(ctx, user, owner, name, query, Kind::Branch).await
}

async fn delete_tag_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<DeleteQuery>,
) -> Response {
    delete_page(ctx, user, owner, name, query, Kind::Tag).await
}

async fn delete(
    ctx: Ctx,
    user: SignedInUser,
    owner: String,
    name: String,
    body: Bytes,
    kind: Kind,
) -> Response {
    if body.len() > MAX_BODY_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(fields) = Fields::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/{}/delete", kind.route());
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "code", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let result = match kind {
        Kind::Branch => code_write::delete_branch(
            &ctx,
            user.actor(),
            DeleteBranch {
                repo: header.repo_ref(),
                name: fields.name.clone(),
                expected_tip: (!fields.expected.is_empty()).then(|| fields.expected.clone()),
            },
        )
        .await
        .map(|_| ()),
        Kind::Tag => code_write::delete_tag(
            &ctx,
            user.actor(),
            DeleteTag {
                repo: header.repo_ref(),
                name: fields.name.clone(),
                expected: None,
            },
        )
        .await
        .map(|_| ()),
    };
    match result {
        Ok(()) => Redirect::to(&header.path(&format!("/{}?done=deleted", kind.route()))).into_response(),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::Invalid { .. }) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            let text = i18n::error_message(i18n::current(), &error);
            delete_view(
                &ctx,
                &user,
                header,
                kind,
                &fields.name,
                Some(fields.expected).filter(|e| !e.is_empty()),
                Some(text),
                &path,
            )
            .await
        }
    }
}

async fn delete_branch(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    delete(ctx, user, owner, name, body, Kind::Branch).await
}

async fn delete_tag(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    delete(ctx, user, owner, name, body, Kind::Tag).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_branch_is_stale_after_ninety_days() {
        let now = 1_000_000_000;
        let day = 86_400;
        assert!(!is_stale(Some(now - 89 * day), now));
        assert!(!is_stale(Some(now - 90 * day), now));
        assert!(is_stale(Some(now - 90 * day - 1), now));
        assert!(!is_stale(None, now));
        assert!(!is_stale(Some(now + day), now));
    }
}
