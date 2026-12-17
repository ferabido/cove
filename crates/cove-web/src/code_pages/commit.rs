//! The commit page (E07.22): `/{owner}/{repo}/commit/{sha}`, its `.diff` and `.patch` downloads and the
//! deferred list of the branches and tags that contain the commit.
//!
//! - **Page.** The message (subject, body; `#123`, `@name` and commit ids linked for what the viewer may see),
//!   author and committer, the parents (a merge commit offers a diff against every parent, `?parent=N`), the
//!   statistics and the diff of the diff component (`diff.rs`; the options are its query parameters) and a link
//!   to the tree at the commit. An abbreviated id redirects to the full one; an unknown id, or a name that is
//!   not a commit, is a plain 404.
//! - **Containing references** are a deferred section (`#containing`, `data-defer-on="visible"`): the page
//!   itself never walks the references. Without JavaScript the section is a link to
//!   `/{owner}/{repo}/-/commit-refs/{sha}`, a page of its own.
//! - **Downloads.** `/commit/{sha}.diff` is the unified diff against the first parent (or `?parent=N`), `.patch`
//!   the same with a mail header (`From`, `Date`, `Subject`) as `git format-patch` writes it. Both are produced
//!   from the structured model, page by page, up to [`MAX_PATCH_BYTES`]; a larger diff is answered with
//!   `413`. A hunk the model cut at its limit is cut in the download too.
//! - **Cache.** The page's `ETag` is the commit plus [`super::page_key`]; the 304 is answered before any git
//!   work when the URL carries the full id.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::code::{self, CommitDetails, ContainingKind, DiffDetail, GetCommit, GetDiff, RevisionKind};
use cove_core::pulls::{self, PickCommit, PickKind, PickOutcome};
use cove_core::{Ctx, Error};
use serde::Deserialize;

use super::diff::{self, DiffBlock, DiffOptions, DiffQuery, PageUrl, Source};
use super::{conditional, enc_path, etag, finish, not_found, page_key, request_uri};
use crate::i18n;
use crate::pages::markup;
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;
use crate::render;

/// The largest `.diff` or `.patch` download.
pub(crate) const MAX_PATCH_BYTES: usize = 32 * 1024 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/commit/{sha}", get(commit))
        .route("/{owner}/{repo}/commit/{sha}/pick", post(pick))
        .route("/{owner}/{repo}/-/commit-refs/{sha}", get(refs_fragment))
}

#[derive(Default, Deserialize)]
pub(crate) struct CommitQuery {
    #[serde(flatten)]
    diff: DiffQuery,
    /// Which parent of a merge commit to compare with (0-based; the first when absent).
    #[serde(default)]
    parent: String,
    /// What a cherry-pick or revert of this commit ended in (a code), shown as a notice.
    #[serde(default)]
    pick: String,
}

fn parent_of(query: &CommitQuery) -> usize {
    query.parent.parse().unwrap_or(0).min(63)
}

fn is_hex(text: &str) -> bool {
    text.len() >= 4 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    Page,
    Diff,
    Patch,
}

struct SignatureView {
    verified: bool,
    state: String,
    reason: String,
    signer: Option<String>,
}

struct PersonView {
    name: String,
    when: String,
    when_title: String,
}

struct ParentView {
    short: String,
    url: String,
    summary: String,
    /// The link that shows the diff against this parent (merge commits only).
    diff_url: Option<String>,
    selected: bool,
}

struct RefChip {
    name: String,
    url: String,
    tag: bool,
}

#[derive(Template)]
#[template(path = "pages/code/commit.html")]
struct CommitPage {
    shell: Shell,
    repo: RepoHeader,
    title: String,
    subject: String,
    body: String,
    truncated: bool,
    sha: String,
    author: PersonView,
    /// Shown when the committer differs from the author.
    committer: Option<PersonView>,
    /// Present when the commit is signed.
    signature: Option<SignatureView>,
    parents: Vec<ParentView>,
    merge: bool,
    root: bool,
    browse_url: String,
    diff_url: String,
    patch_url: String,
    containing_url: String,
    diff: DiffBlock,
    /// The form that cherry-picks or reverts the commit (E11.31), for writers.
    pick: Option<PickForm>,
    /// The refusal of the last attempt.
    pick_notice: Option<String>,
}

/// The form of a cherry-pick or revert.
struct PickForm {
    action: String,
    merge: bool,
    parents: usize,
    default_branch: String,
}

#[derive(Template)]
#[template(path = "pages/code/commit_refs.html")]
struct RefsPage {
    shell: Shell,
    repo: RepoHeader,
    short: String,
    back: String,
    refs: Vec<RefChip>,
    truncated: bool,
}

async fn commit(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, spec)): Path<(String, String, String)>,
    Query(query): Query<CommitQuery>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let uri = request_uri(&uri);
    let (sha, form) = match (spec.strip_suffix(".diff"), spec.strip_suffix(".patch")) {
        (Some(sha), _) => (sha.to_owned(), Form::Diff),
        (_, Some(sha)) => (sha.to_owned(), Form::Patch),
        _ => (spec.clone(), Form::Page),
    };
    if !is_hex(&sha) {
        return not_found();
    }
    let sha = sha.to_ascii_lowercase();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let repo = header.repo_ref();
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let full = matches!(sha.len(), 40 | 64);
    let key = format!(
        "{}|sig{}",
        page_key(&shell, &header, &uri),
        cove_core::signing::key_set_version(&ctx).await.unwrap_or(0)
    );
    if form == Form::Page && full {
        let tag = etag(&key, &sha);
        if let Some(response) = conditional(&headers, &tag) {
            return response;
        }
    }
    let details = match code::get_commit(
        &ctx,
        viewer.actor(),
        GetCommit {
            repo: repo.clone(),
            rev: Some(sha.clone()),
            containing: false,
        },
    )
    .await
    {
        Ok(details) if details.revision.kind == RevisionKind::Commit => details,
        Ok(_) | Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    let commit_id = details.commit.id.clone();
    if commit_id != sha {
        let suffix = match form {
            Form::Page => "",
            Form::Diff => ".diff",
            Form::Patch => ".patch",
        };
        let query = uri
            .split_once('?')
            .map_or(String::new(), |(_, q)| format!("?{q}"));
        return Redirect::to(&format!("/{owner}/{name}/commit/{commit_id}{suffix}{query}")).into_response();
    }
    let parent = parent_of(&query);
    match form {
        Form::Page => page(&ctx, &viewer, header, shell, &key, details, &query, parent, &uri).await,
        Form::Diff | Form::Patch => download(&ctx, &viewer, &repo, &details, form, parent, &uri).await,
    }
}

#[allow(clippy::too_many_arguments, reason = "the pieces of one page")]
async fn page(
    ctx: &Ctx,
    viewer: &Viewer,
    header: RepoHeader,
    shell: Shell,
    key: &str,
    details: CommitDetails,
    query: &CommitQuery,
    parent: usize,
    uri: &str,
) -> Response {
    let (owner, name) = (header.owner.clone(), header.name.clone());
    let repo = header.repo_ref();
    let can_pick = header.can_write && !header.archived;
    let default_branch = header.default_branch.clone();
    let commit = &details.commit;
    let opts = DiffOptions::from_query(&query.diff);
    let diff_input = |view| GetDiff {
        repo: repo.clone(),
        rev: Some(commit.id.clone()),
        parent: Some(parent),
        view,
    };
    let result = match code::get_diff(ctx, viewer.actor(), diff_input(opts.service_view())).await {
        Ok(result) => result,
        Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, uri),
    };
    let stats = if opts.is_first() && result.files.next_cursor.is_some() {
        code::get_diff(ctx, viewer.actor(), diff_input(opts.stats_view()))
            .await
            .ok()
    } else {
        None
    };
    let mut page_url = PageUrl::new(format!("/{owner}/{name}/commit/{}", commit.id));
    if parent > 0 {
        page_url = page_url.with_extra("parent", parent.to_string());
    }
    let source = Source {
        owner: &owner,
        name: &name,
        page: page_url,
    };
    let block = diff::build(&source, &result, stats.as_ref(), &opts).await;

    let message = commit.message.clone().unwrap_or_else(|| commit.summary.clone());
    let linked = markup::link_text(ctx, viewer.actor(), &repo, &owner, &name, message.trim_end()).await;
    let (subject, body) = match linked.split_once('\n') {
        Some((subject, rest)) => (subject.to_owned(), rest.trim_matches('\n').to_owned()),
        None => (linked, String::new()),
    };
    let person = |p: &code::Person| PersonView {
        name: p.name.clone(),
        when: p.time.map(i18n::ago).unwrap_or_default(),
        when_title: p.time.map(i18n::datetime).unwrap_or_default(),
    };
    let committer = (commit.committer.name != commit.author.name
        || commit.committer.email != commit.author.email
        || commit.committer.time != commit.author.time)
        .then(|| person(&commit.committer));
    let merge = commit.parents.len() > 1;
    let base = format!("/{owner}/{name}/commit");
    let parents = details
        .parents
        .iter()
        .enumerate()
        .map(|(i, p)| ParentView {
            short: p.id.chars().take(8).collect(),
            url: format!("{base}/{}", p.id),
            summary: p.summary.clone(),
            diff_url: merge.then(|| {
                if i == 0 {
                    format!("{base}/{}", commit.id)
                } else {
                    format!("{base}/{}?parent={i}", commit.id)
                }
            }),
            selected: i == parent,
        })
        .collect();
    let short: String = commit.id.chars().take(8).collect();
    let extra = if parent > 0 {
        format!("?parent={parent}")
    } else {
        String::new()
    };
    let page = CommitPage {
        title: format!("{} · {owner}/{name}@{short}", commit.summary),
        shell,
        repo: header,
        subject,
        body,
        truncated: details.message_truncated,
        sha: commit.id.clone(),
        author: person(&commit.author),
        committer,
        signature: commit
            .signature
            .as_ref()
            .filter(|s| s.state != cove_core::signing::SignatureState::Unsigned)
            .map(|s| SignatureView {
                verified: s.state == cove_core::signing::SignatureState::Verified,
                state: i18n::t(&format!("commit.sig_{}", s.state.as_str())).into_owned(),
                reason: i18n::t(&format!("commit.sig_reason_{}", s.reason)).into_owned(),
                signer: s.signer.as_ref().map(|u| u.login.clone()),
            }),
        parents,
        merge,
        root: commit.parents.is_empty(),
        browse_url: format!("/{owner}/{name}/src/commit/{}", commit.id),
        diff_url: format!("{base}/{}.diff{extra}", commit.id),
        patch_url: format!("{base}/{}.patch{extra}", commit.id),
        containing_url: format!("/{owner}/{name}/-/commit-refs/{}", commit.id),
        diff: block,
        pick: (can_pick && !commit.parents.is_empty()).then(|| PickForm {
            action: format!("{base}/{}/pick", commit.id),
            merge,
            parents: commit.parents.len(),
            default_branch: default_branch.clone(),
        }),
        pick_notice: match query.pick.as_str() {
            "" => None,
            "conflict" | "nothing_to_commit" | "branch_exists" | "invalid" => {
                Some(i18n::t(&format!("commit.pick_{}", query.pick)).into_owned())
            }
            _ => Some(i18n::t("commit.pick_invalid").into_owned()),
        },
    };
    finish(render(&page), Some(&etag(key, &commit.id)))
}

// ---------------------------------------------------------------------------------------------------
// Downloads

async fn download(
    ctx: &Ctx,
    viewer: &Viewer,
    repo: &cove_core::repos::RepoRef,
    details: &CommitDetails,
    form: Form,
    parent: usize,
    uri: &str,
) -> Response {
    let commit = &details.commit;
    let mut text = String::new();
    if form == Form::Patch {
        text.push_str(&patch_header(commit));
    }
    let mut cursor = None;
    loop {
        let view = code::DiffView {
            detail: DiffDetail::Hunks,
            files: Some(code::MAX_DIFF_FILES),
            max_lines: Some(code::MAX_DIFF_LINES),
            totals: false,
            cursor,
            ..code::DiffView::default()
        };
        let page = match code::get_diff(
            ctx,
            viewer.actor(),
            GetDiff {
                repo: repo.clone(),
                rev: Some(commit.id.clone()),
                parent: Some(parent),
                view,
            },
        )
        .await
        {
            Ok(page) => page,
            Err(Error::Invalid { .. }) => return not_found(),
            Err(error) => return repo_header::failure(&error, uri),
        };
        for file in &page.files.items {
            diff::patch_text(file, &mut text);
        }
        if text.len() > MAX_PATCH_BYTES {
            return (StatusCode::PAYLOAD_TOO_LARGE, "the diff is too large to download").into_response();
        }
        match page.files.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let mut response = ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response();
    let headers = response.headers_mut();
    if let Ok(tag) = HeaderValue::from_str(&format!("\"{}-{parent}-{}\"", commit.id, form == Form::Patch)) {
        headers.insert(header::ETAG, tag);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=0, must-revalidate"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn patch_header(commit: &code::Commit) -> String {
    let (subject, rest) = match commit.message.as_deref() {
        Some(message) => match message.split_once('\n') {
            Some((s, r)) => (s.to_owned(), r.trim_matches('\n').to_owned()),
            None => (message.to_owned(), String::new()),
        },
        None => (commit.summary.clone(), String::new()),
    };
    let mut out = format!(
        "From {} Mon Sep 17 00:00:00 2001\nFrom: {} <{}>\nDate: {}\nSubject: [PATCH] {subject}\n\n",
        commit.id,
        commit.author.name,
        commit.author.email,
        rfc2822(commit.author.time.unwrap_or(0), commit.author.offset_minutes),
    );
    if !rest.is_empty() {
        out.push_str(&rest);
        out.push('\n');
    }
    out.push_str("---\n\n");
    out
}

/// `Tue, 5 Mar 2024 12:30:00 +0100` for Unix seconds and a zone offset in minutes.
pub(crate) fn rfc2822(time: i64, offset_minutes: i32) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local = time + i64::from(offset_minutes) * 60;
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let off = offset_minutes.unsigned_abs();
    format!(
        "{}, {day} {} {year} {:02}:{:02}:{:02} {sign}{:02}{:02}",
        DAYS[usize::try_from(days.rem_euclid(7)).unwrap_or(0)],
        MONTHS[usize::try_from(month - 1).unwrap_or(0)],
        secs / 3600,
        secs % 3600 / 60,
        secs % 60,
        off / 60,
        off % 60,
    )
}

// ---------------------------------------------------------------------------------------------------
// Containing references

async fn refs_fragment(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, sha)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    if !is_hex(&sha) {
        return not_found();
    }
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let details = match code::get_commit(
        &ctx,
        viewer.actor(),
        GetCommit {
            repo: header.repo_ref(),
            rev: Some(sha.to_ascii_lowercase()),
            containing: true,
        },
    )
    .await
    {
        Ok(details) if details.revision.kind == RevisionKind::Commit => details,
        Ok(_) | Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    let refs = details
        .containing
        .iter()
        .map(|r| {
            let tag = r.kind == ContainingKind::Tag;
            RefChip {
                url: format!(
                    "/{owner}/{name}/src/{}/{}",
                    if tag { "tag" } else { "branch" },
                    enc_path(&r.name)
                ),
                name: r.name.clone(),
                tag,
            }
        })
        .collect();
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let page = RefsPage {
        shell,
        short: details.commit.id.chars().take(8).collect(),
        back: format!("/{owner}/{name}/commit/{}", details.commit.id),
        repo: header,
        refs,
        truncated: details.containing_truncated,
    };
    finish(render(&page), None)
}

// ---------------------------------------------------------------------------------------------------
// Cherry-pick and revert (E11.31)

async fn pick(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, sha)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(form) = crate::pages::issue_page::Form::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !is_hex(&sha) {
        return not_found();
    }
    let kind = match form.get("action") {
        "revert" => PickKind::Revert,
        "cherry_pick" => PickKind::CherryPick,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let back =
        |code: &str| Redirect::to(&format!("/{owner}/{name}/commit/{sha}?pick={code}")).into_response();
    let text = |key: &str| Some(form.get(key).trim().to_owned()).filter(|t| !t.is_empty());
    let result = pulls::pick_commit(
        &ctx,
        user.actor(),
        PickCommit {
            repo: cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
            commit: sha.clone(),
            kind,
            onto: text("onto"),
            new_branch: text("new_branch"),
            mainline: form.get("mainline").parse().ok(),
            open_pull_request: form.get("open_pull_request") == "1",
            title: None,
            body: None,
        },
    )
    .await;
    match result {
        Ok(PickOutcome::Picked(done)) => match done.pull_request {
            Some(pull) => {
                Redirect::to(&format!("/{owner}/{name}/pulls/{}", pull.issue.number)).into_response()
            }
            None => Redirect::to(&format!("/{owner}/{name}/src/branch/{}", done.branch)).into_response(),
        },
        Ok(_) => back("conflict"),
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::Conflict { code }) => back(code),
        Err(_) => back("invalid"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_rfc2822() {
        assert_eq!(rfc2822(0, 0), "Thu, 1 Jan 1970 00:00:00 +0000");
        assert_eq!(rfc2822(1_709_641_800, 60), "Tue, 5 Mar 2024 13:30:00 +0100");
        assert_eq!(rfc2822(1_709_641_800, -330), "Tue, 5 Mar 2024 07:00:00 -0530");
        assert_eq!(rfc2822(951_782_400, 0), "Tue, 29 Feb 2000 00:00:00 +0000");
    }

    #[test]
    fn ids_are_hex() {
        assert!(is_hex("abcd"));
        assert!(!is_hex("abc"));
        assert!(!is_hex("abcg"));
    }
}
