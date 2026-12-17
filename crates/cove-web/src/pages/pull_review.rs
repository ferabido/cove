//! Reviews of a pull request on the web (E11.25, E11.26): inline comments, threads, the pending review and its
//! submission, review requests, viewed marks and the choice of what the diff shows.
//!
//! Everything works without script: the "+" link of a diff line opens the comment form of that line
//! (`?cpath=..&side=..&line=..#review-form` on the files tab), a comment is posted to
//! `POST /pulls/{n}/comments` (`mode=review` collects it in the viewer's pending review, `mode=single` publishes
//! it at once), threads have reply/resolve/reopen forms, the review panel finishes the pending review
//! (`POST /pulls/{n}/review`) or throws it away (`POST /pulls/{n}/review/discard`). Viewed marks are stored per
//! user, file and blob (`POST /pulls/{n}/viewed`): a file changed since it was marked shows as "changed since
//! viewed" and is not counted as viewed. What the diff shows (`?scope=`, `?from=&to=`) is chosen with a plain
//! GET form; "since my last review" compares the head with the commit of the viewer's latest submitted review.
//! Who may do what is decided by the services (the page hides controls that need a sign-in).

use std::collections::HashMap;

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::post;
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::IssueRef;
use cove_core::pulls::{
    self, CreateReviewComment, DiffSide, ListReviewThreads, PullRequest, ReplyToThread, ReviewDecision,
    ReviewRequestChange, ReviewState, ReviewSummary, ReviewTarget, ReviewVerdict, ReviewerState,
    SubmitReview, ThreadFilter, ThreadRef,
};
use cove_core::users::UserRef;
use cove_core::{Ctx, PageRequest, ReviewThreadId};

use super::issue_page::{Form, Person, parse_number, when};
use super::markup;
use super::pull_files::{FilesQuery, Notice, render_files};
use super::repo_header::RepoHeader;
use crate::code_pages::diff::DiffBlock;
use crate::i18n;

/// The most threads and commits the files tab loads.
const THREADS_MAX: u32 = 200;
const COMMITS_MAX: u32 = 100;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/pulls/{number}/comments", post(comment))
        .route("/{owner}/{repo}/pulls/{number}/review", post(submit))
        .route("/{owner}/{repo}/pulls/{number}/review/discard", post(discard))
        .route(
            "/{owner}/{repo}/pulls/{number}/threads/{thread}/{action}",
            post(thread_action),
        )
        .route("/{owner}/{repo}/pulls/{number}/viewed", post(viewed))
        .route("/{owner}/{repo}/pulls/{number}/review-requests", post(requests))
}

// ---------------------------------------------------------------------------------------------------
// What the files tab shows

/// The comment form of one line.
pub(crate) struct LineForm {
    pub(crate) action: String,
    pub(crate) path: String,
    pub(crate) side: &'static str,
    pub(crate) line: String,
    pub(crate) start: u32,
    pub(crate) draft: String,
    pub(crate) pending: bool,
}

/// The panel with the viewer's pending review.
pub(crate) struct ReviewPanel {
    pub(crate) show: bool,
    pub(crate) comments: i64,
    pub(crate) pending: bool,
    pub(crate) submit_action: String,
    pub(crate) discard_action: String,
    pub(crate) back: String,
    pub(crate) own: bool,
}

/// The selectors of what the diff shows.
pub(crate) struct ScopeView {
    pub(crate) action: String,
    pub(crate) scope: String,
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) has_since: bool,
    pub(crate) commits: Vec<ScopeCommit>,
}

pub(crate) struct ScopeCommit {
    pub(crate) id: String,
    pub(crate) label: String,
}

/// What `render_files` gets back.
pub(crate) struct FilesReview {
    pub(crate) panel: ReviewPanel,
    pub(crate) scope: ScopeView,
    pub(crate) form: Option<LineForm>,
}

/// One comment of a thread.
struct CommentView {
    author: String,
    avatar: String,
    when: String,
    when_title: String,
    html: String,
    pending: bool,
    /// The id of a comment with a suggestion that can still be applied.
    suggestion: Option<i64>,
}

/// One thread under a file.
struct ThreadView {
    id: i64,
    lines: String,
    outdated: bool,
    resolved: bool,
    code: Vec<(u32, String)>,
    comments: Vec<CommentView>,
    action: String,
}

#[derive(Template)]
#[template(path = "pages/pulls/threads.html")]
struct ThreadsFragment<'a> {
    threads: &'a [ThreadView],
    csrf: &'a str,
    signed_in: bool,
    back: &'a str,
}

/// The commit of the viewer's latest submitted review.
pub(crate) async fn last_review_commit(ctx: &Ctx, viewer: &Viewer, pull: &IssueRef) -> Option<String> {
    let user = viewer.user_id()?;
    let mut page = PageRequest::first().with_limit(100);
    let mut found = None;
    loop {
        let list = pulls::list_reviews(ctx, viewer.actor(), pull.clone(), page)
            .await
            .ok()?;
        for review in &list.items {
            if review.state != ReviewState::Pending && review.reviewer.as_ref().is_some_and(|r| r.id == user)
            {
                found = Some(review.commit_id.clone());
            }
        }
        match list.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(100),
            None => return found,
        }
    }
}

fn side_of(text: &str) -> DiffSide {
    if text == "old" {
        DiffSide::Old
    } else {
        DiffSide::New
    }
}

fn side_name(side: DiffSide) -> &'static str {
    match side {
        DiffSide::Old => "old",
        DiffSide::New => "new",
    }
}

/// A same-site URL to go back to (never an absolute or protocol-relative one).
fn safe_back(text: &str, fallback: &str) -> String {
    if text.starts_with('/') && !text.starts_with("//") && !text.contains('\\') {
        text.to_owned()
    } else {
        fallback.to_owned()
    }
}

/// Loads what the files tab adds: the review panel, the selectors, the line form, the threads and viewed
/// marks of the files (put into `block`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn load_files(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    pull: &PullRequest,
    reference: &IssueRef,
    block: &mut DiffBlock,
    scope: &str,
    query: &FilesQuery,
    notice: &Notice,
    can_comment: bool,
) -> FilesReview {
    let number = pull.issue.number;
    let base = header.path(&format!("/pulls/{number}"));
    let back = format!("{base}/files");
    let signed_in = viewer.is_signed_in() && !header.archived;
    let csrf = viewer.csrf().as_str().to_owned();

    // Reviews of the viewer: the pending one.
    let mut pending_comments = 0;
    let mut pending = false;
    if signed_in
        && let Ok(list) = pulls::list_reviews(
            ctx,
            viewer.actor(),
            reference.clone(),
            PageRequest::first().with_limit(100),
        )
        .await
    {
        for review in list.items {
            if review.state == ReviewState::Pending
                && review.reviewer.as_ref().map(|r| r.id) == viewer.user_id()
            {
                pending = true;
                pending_comments = i64::try_from(review.comment_count).unwrap_or(0);
            }
        }
    }
    let own = pull
        .issue
        .author
        .as_ref()
        .is_some_and(|a| Some(a.id) == viewer.user_id());
    let panel = ReviewPanel {
        show: signed_in && pull.pull_state == pulls::PullState::Open,
        comments: pending_comments,
        pending,
        submit_action: format!("{base}/review"),
        discard_action: format!("{base}/review/discard"),
        back: back.clone(),
        own,
    };

    // The selectors.
    let commits = pulls::list_pull_commits(
        ctx,
        viewer.actor(),
        pulls::ListPullCommits {
            pull: reference.clone(),
            with_total: false,
            page: PageRequest::first().with_limit(COMMITS_MAX),
        },
    )
    .await
    .map(|l| l.commits.items)
    .unwrap_or_default();
    let has_since = match last_review_commit(ctx, viewer, reference).await {
        Some(commit) => commit != pull.head_commit,
        None => false,
    };
    let scope_view = ScopeView {
        action: back.clone(),
        scope: scope.to_owned(),
        from: query.from.clone(),
        to: query.to.clone(),
        has_since,
        commits: commits
            .iter()
            .rev()
            .map(|c| ScopeCommit {
                id: c.id.clone(),
                label: format!("{} {}", &c.id[..c.id.len().min(8)], c.summary),
            })
            .collect(),
    };

    // The line form.
    let line: u32 = query.line.parse().unwrap_or(0);
    let form = (can_comment && !query.cpath.is_empty() && line > 0).then(|| LineForm {
        action: format!("{base}/comments"),
        path: query.cpath.clone(),
        side: side_name(side_of(&query.side)),
        line: line.to_string(),
        start: query.start.parse().unwrap_or(0),
        draft: notice.draft.clone(),
        pending,
    });

    // Threads per file, rendered and attached to the files of this chunk.
    let threads = pulls::list_review_threads(
        ctx,
        viewer.actor(),
        ListReviewThreads {
            pull: reference.clone(),
            filter: ThreadFilter::All,
            path: None,
        },
        PageRequest::first().with_limit(THREADS_MAX),
    )
    .await
    .map(|p| p.items)
    .unwrap_or_default();
    let rendered: Vec<_> = threads
        .iter()
        .flat_map(|t| t.comments.iter())
        .map(|c| {
            (
                c.id.get(),
                markup::render(Some(&format!("rc:{}", c.id.get())), &c.body),
            )
        })
        .collect();
    let htmls: Vec<&str> = rendered.iter().map(|(_, r)| r.html()).collect();
    let targets = markup::resolve(ctx, viewer.actor(), &header.repo_ref(), Some(number), &htmls).await;
    let html_of: HashMap<i64, String> = rendered
        .iter()
        .map(|(id, r)| (*id, markup::link(r.html(), &targets, &header.owner, &header.name)))
        .collect();
    let mut per_path: HashMap<&str, Vec<ThreadView>> = HashMap::new();
    for t in &threads {
        let lines = if t.start_line == t.line || t.start_line == 0 {
            i18n::tf("pulls.thread_line", "n", &t.line.to_string())
        } else {
            i18n::tf2(
                "pulls.thread_lines",
                "from",
                &t.start_line.to_string(),
                "to",
                &t.line.to_string(),
            )
        };
        per_path.entry(t.path.as_str()).or_default().push(ThreadView {
            id: t.id.get(),
            lines,
            outdated: t.outdated,
            resolved: t.resolved.is_some(),
            code: t
                .code
                .lines
                .iter()
                .enumerate()
                .map(|(i, l)| (t.code.first_line + u32::try_from(i).unwrap_or(0), l.clone()))
                .collect(),
            comments: t
                .comments
                .iter()
                .map(|c| {
                    let person = c.author.as_ref().map(Person::of);
                    let (ago, title) = when(c.created_at);
                    CommentView {
                        author: person
                            .as_ref()
                            .map_or_else(|| i18n::t("issues.ghost").into_owned(), |p| p.name.clone()),
                        avatar: person.map_or_else(|| "/-/avatar/ghost".to_owned(), |p| p.avatar),
                        when: ago,
                        when_title: title,
                        html: html_of.get(&c.id.get()).cloned().unwrap_or_default(),
                        pending: c.pending,
                        suggestion: (!c.pending && !t.outdated && pulls::suggestion_of(&c.body).is_some())
                            .then(|| c.id.get()),
                    }
                })
                .collect(),
            action: format!("{base}/threads/{}", t.id.get()),
        });
    }

    // Viewed marks.
    let viewed: HashMap<String, String> = if viewer.is_signed_in() {
        pulls::list_viewed_files(ctx, viewer.actor(), reference.clone())
            .await
            .map(|v| v.into_iter().map(|f| (f.path, f.blob_id)).collect())
            .unwrap_or_default()
    } else {
        HashMap::new()
    };
    let mut viewed_count = 0;
    for file in &mut block.files {
        if let Some(list) = per_path.get(file.path.as_str()) {
            let fragment = ThreadsFragment {
                threads: list,
                csrf: &csrf,
                signed_in,
                back: &back,
            };
            file.after = render_fragment(&fragment);
        }
        if viewer.is_signed_in() && matches!(scope, "") {
            let mark = viewed.get(&file.path);
            let on = mark.is_some_and(|b| *b == file.blob);
            let stale = mark.is_some() && !on;
            viewed_count += usize::from(on);
            file.viewed = Some(crate::code_pages::diff::ViewedMark {
                action: format!("{base}/viewed"),
                on,
                stale,
                back: format!("{back}#{}", file.id),
            });
        }
    }
    block.viewed_total = i64::try_from(viewed_count).unwrap_or(0);
    FilesReview {
        panel,
        scope: scope_view,
        form,
    }
}

fn render_fragment(fragment: &ThreadsFragment<'_>) -> String {
    fragment.render().unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------
// The conversation's sidebar

/// One reviewer of the sidebar.
pub(crate) struct ReviewerView {
    pub(crate) name: String,
    pub(crate) avatar: String,
    pub(crate) state: &'static str,
    pub(crate) label: String,
    pub(crate) stale: bool,
}

/// One open review request.
pub(crate) struct RequestView {
    pub(crate) name: String,
    pub(crate) team: bool,
    pub(crate) value: String,
}

/// The review section of the sidebar.
pub(crate) struct ReviewSidebar {
    pub(crate) decision: &'static str,
    pub(crate) decision_label: String,
    pub(crate) reviewers: Vec<ReviewerView>,
    pub(crate) requested: Vec<RequestView>,
    pub(crate) can_request: bool,
    pub(crate) action: String,
}

pub(crate) fn sidebar(
    header: &RepoHeader,
    pull: &PullRequest,
    summary: Option<&ReviewSummary>,
    can_request: bool,
) -> Option<ReviewSidebar> {
    let summary = summary?;
    let (decision, label) = match summary.decision {
        ReviewDecision::Approved => ("approved", "pulls.decision_approved"),
        ReviewDecision::ChangesRequested => ("changes_requested", "pulls.decision_changes"),
        _ => ("review_required", "pulls.decision_required"),
    };
    Some(ReviewSidebar {
        decision,
        decision_label: i18n::t(label).into_owned(),
        reviewers: summary
            .reviewers
            .iter()
            .map(|r| {
                let person = r.reviewer.as_ref().map(Person::of);
                let (state, label) = match r.state {
                    ReviewerState::Approved => ("approved", "pulls.reviewer_approved"),
                    ReviewerState::ChangesRequested => ("changes_requested", "pulls.reviewer_changes"),
                    ReviewerState::Commented => ("commented", "pulls.reviewer_commented"),
                    _ => ("dismissed", "pulls.reviewer_dismissed"),
                };
                ReviewerView {
                    name: person
                        .as_ref()
                        .map_or_else(|| i18n::t("issues.ghost").into_owned(), |p| p.name.clone()),
                    avatar: person.map_or_else(|| "/-/avatar/ghost".to_owned(), |p| p.avatar),
                    state,
                    label: i18n::t(label).into_owned(),
                    stale: r.stale,
                }
            })
            .collect(),
        requested: summary
            .requested
            .iter()
            .map(|r| match (&r.user, &r.team) {
                (_, Some(team)) => RequestView {
                    name: team.name.clone(),
                    team: true,
                    value: team.name.clone(),
                },
                (Some(user), None) => RequestView {
                    name: user.name.clone(),
                    team: false,
                    value: user.name.clone(),
                },
                _ => RequestView {
                    name: i18n::t("issues.ghost").into_owned(),
                    team: false,
                    value: String::new(),
                },
            })
            .collect(),
        can_request: can_request && pull.pull_state == pulls::PullState::Open,
        action: header.path(&format!("/pulls/{}/review-requests", pull.issue.number)),
    })
}

// ---------------------------------------------------------------------------------------------------
// Forms

struct Args {
    owner: String,
    name: String,
    number: i64,
    form: Form,
    reference: IssueRef,
    back: String,
    page_path: String,
}

fn args(owner: &str, name: &str, number: &str, body: &Bytes) -> Option<Args> {
    let number = parse_number(number)?;
    let form = Form::parse(body)?;
    let page_path = format!("/{owner}/{name}/pulls/{number}");
    let back = safe_back(form.get("back"), &format!("{page_path}/files"));
    Some(Args {
        owner: owner.to_owned(),
        name: name.to_owned(),
        number,
        reference: IssueRef::new(cove_core::repos::RepoRef::name(owner, name), number),
        form,
        back,
        page_path,
    })
}

fn bad() -> Response {
    StatusCode::BAD_REQUEST.into_response()
}

/// Shows the files tab again with the refusal text.
async fn refused(
    ctx: &Ctx,
    user: &SignedInUser,
    a: &Args,
    error: cove_core::Error,
    draft: &str,
    query: FilesQuery,
) -> Response {
    match error {
        cove_core::Error::NotFound => StatusCode::NOT_FOUND.into_response(),
        cove_core::Error::Forbidden => StatusCode::FORBIDDEN.into_response(),
        cove_core::Error::Unauthenticated => {
            Redirect::to(&super::shell::sign_in_url(&a.page_path)).into_response()
        }
        error => {
            let text = i18n::error_message(i18n::current(), &error);
            render_files(
                ctx,
                user.viewer(),
                &a.owner,
                &a.name,
                a.number,
                &query,
                &format!("{}/files", a.page_path),
                Notice {
                    error: Some(text),
                    draft: draft.to_owned(),
                },
            )
            .await
        }
    }
}

fn line_query(a: &Args) -> FilesQuery {
    FilesQuery {
        cpath: a.form.get("path").to_owned(),
        side: a.form.get("side").to_owned(),
        line: a.form.get("line").to_owned(),
        start: a.form.get("start_line").to_owned(),
        ..FilesQuery::default()
    }
}

async fn comment(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(a) = args(&owner, &name, &number, &body) else {
        return bad();
    };
    let line: u32 = a.form.get("line").parse().unwrap_or(0);
    let start: u32 = a.form.get("start_line").parse().unwrap_or(0);
    let text = a.form.get("body").to_owned();
    let review = a.form.get("mode") != "single";
    let result = async {
        if review {
            pulls::start_review(
                &ctx,
                user.actor(),
                ReviewTarget {
                    pull: a.reference.clone(),
                },
            )
            .await?;
        }
        pulls::create_review_comment(
            &ctx,
            user.actor(),
            CreateReviewComment {
                pull: a.reference.clone(),
                review: None,
                path: a.form.get("path").to_owned(),
                side: side_of(a.form.get("side")),
                line,
                start_line: (start > 0 && start != line).then_some(start),
                commit: None,
                body: text.clone(),
            },
        )
        .await
    }
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("{}#review-panel", a.back)).into_response(),
        Err(error) => refused(&ctx, &user, &a, error, &text, line_query(&a)).await,
    }
}

async fn submit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(a) = args(&owner, &name, &number, &body) else {
        return bad();
    };
    let verdict = match a.form.get("verdict") {
        "approve" => ReviewVerdict::Approve,
        "request_changes" => ReviewVerdict::RequestChanges,
        "comment" => ReviewVerdict::Comment,
        _ => return bad(),
    };
    let result = pulls::submit_review(
        &ctx,
        user.actor(),
        SubmitReview {
            pull: a.reference.clone(),
            review: None,
            verdict,
            body: a.form.get("body").to_owned(),
        },
    )
    .await;
    match result {
        Ok(_) => Redirect::to(&format!("{}#timeline", a.page_path)).into_response(),
        Err(error) => refused(&ctx, &user, &a, error, "", FilesQuery::default()).await,
    }
}

async fn discard(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(a) = args(&owner, &name, &number, &body) else {
        return bad();
    };
    match pulls::discard_review(
        &ctx,
        user.actor(),
        ReviewTarget {
            pull: a.reference.clone(),
        },
    )
    .await
    {
        Ok(()) => Redirect::to(&a.back).into_response(),
        Err(error) => refused(&ctx, &user, &a, error, "", FilesQuery::default()).await,
    }
}

async fn thread_action(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number, thread, action)): Path<(String, String, String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(a) = args(&owner, &name, &number, &body) else {
        return bad();
    };
    let Ok(thread) = thread.parse::<i64>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = ReviewThreadId::new(thread);
    let thread_ref = ThreadRef {
        pull: a.reference.clone(),
        thread: id,
    };
    let text = a.form.get("body").to_owned();
    let result = match action.as_str() {
        "reply" => pulls::reply_to_thread(
            &ctx,
            user.actor(),
            ReplyToThread {
                pull: a.reference.clone(),
                thread: id,
                review: None,
                body: text.clone(),
            },
        )
        .await
        .map(|_| ()),
        "resolve" => pulls::resolve_thread(&ctx, user.actor(), thread_ref)
            .await
            .map(|_| ()),
        "reopen" => pulls::reopen_thread(&ctx, user.actor(), thread_ref)
            .await
            .map(|_| ()),
        "apply" => {
            let comment = a.form.get("comment").parse::<i64>().unwrap_or(0);
            pulls::apply_suggestions(
                &ctx,
                user.actor(),
                pulls::ApplySuggestions {
                    pull: a.reference.clone(),
                    comments: vec![cove_core::ReviewCommentId::new(comment)],
                    message: None,
                },
            )
            .await
            .map(|_| ())
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    match result {
        Ok(()) => Redirect::to(&format!("{}#thread-{thread}", a.back)).into_response(),
        Err(error) => refused(&ctx, &user, &a, error, "", FilesQuery::default()).await,
    }
}

async fn viewed(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(a) = args(&owner, &name, &number, &body) else {
        return bad();
    };
    let result = pulls::set_file_viewed(
        &ctx,
        user.actor(),
        pulls::SetFileViewed {
            pull: a.reference.clone(),
            path: a.form.get("path").to_owned(),
            viewed: a.form.get("viewed") == "1",
        },
    )
    .await;
    match result {
        Ok(()) => Redirect::to(&a.back).into_response(),
        Err(error) => refused(&ctx, &user, &a, error, "", FilesQuery::default()).await,
    }
}

async fn requests(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(a) = args(&owner, &name, &number, &body) else {
        return bad();
    };
    let change = |users: Vec<UserRef>, teams: Vec<String>| ReviewRequestChange {
        pull: a.reference.clone(),
        users,
        teams,
    };
    let result = if a.form.get("action") == "remove" {
        let value = a.form.get("name").to_owned();
        let change = if a.form.get("team") == "1" {
            change(Vec::new(), vec![value])
        } else {
            change(vec![UserRef::Name(value)], Vec::new())
        };
        pulls::remove_review_requests(&ctx, user.actor(), change)
            .await
            .map(|_| ())
    } else {
        let names: Vec<UserRef> = a
            .form
            .get("users")
            .split([',', ' ', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| UserRef::Name(s.trim_start_matches('@').to_owned()))
            .collect();
        pulls::request_reviews(&ctx, user.actor(), change(names, Vec::new()))
            .await
            .map(|_| ())
    };
    match result {
        Ok(()) => Redirect::to(&format!("{}#side-reviews", a.page_path)).into_response(),
        Err(cove_core::Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(cove_core::Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(cove_core::Error::Unauthenticated) => {
            Redirect::to(&super::shell::sign_in_url(&a.page_path)).into_response()
        }
        Err(error) => {
            let loc = super::issue_page::Loc::new(&owner, &name, a.number, &a.page_path)
                .wanting(super::issue_page::Want::Pull);
            super::issue_page::finish(&ctx, &user, &loc, Err(error), None).await
        }
    }
}
