//! The Actions pages (E22.4): the run list of a repository (`/{owner}/{repo}/actions`, filters in the URL),
//! one run with its jobs, steps and log (`/actions/runs/{number}?job=ID`), the live log as server-sent
//! events (`/actions/runs/{number}/jobs/{job}/stream`), the buttons to cancel, run again and approve, and
//! the status badge of a workflow (`/actions/workflows/{file}/badge.svg`).
//!
//! The log is user content: every line is escaped and its ANSI colours become classes ([`ansi_html`]); the
//! page works without JavaScript (steps fold with `<details>`, the log is rendered by the server), the
//! module `actions-log.js` only appends what the stream brings.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use askama::Template;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::actions::artifacts;
use cove_core::actions::logs::{self, JobLog, LogLine, LogQuery, Step};
use cove_core::actions::runs::{self, Job, Run, RunQuery, Status};
use cove_core::repos::RepoRef;
use cove_core::{ActionJobId, Ctx, Cursor, Error, PageRequest};
use serde::Deserialize;

use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n;
use crate::render;

const PAGE_SIZE: u32 = 30;
/// Lines the page renders at once.
const LINES_PER_PAGE: u32 = 1000;
/// Lines one stream message carries at most.
const STREAM_BATCH: u32 = 500;
/// How long a stream stays open before the browser reconnects.
const STREAM_MAX: Duration = Duration::from_secs(30 * 60);
const POLL: Duration = Duration::from_millis(700);
const PING_EVERY: u32 = 20;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/actions", get(list))
        .route("/{owner}/{repo}/actions/runs/{number}", get(run_page))
        .route(
            "/{owner}/{repo}/actions/runs/{number}/jobs/{job}/stream",
            get(stream),
        )
        .route("/{owner}/{repo}/actions/runs/{number}/cancel", post(cancel))
        .route("/{owner}/{repo}/actions/runs/{number}/rerun", post(rerun))
        .route("/{owner}/{repo}/actions/runs/{number}/approve", post(approve))
        .route(
            "/{owner}/{repo}/actions/runs/{number}/artifacts/{id}",
            get(artifact_download),
        )
        .route(
            "/{owner}/{repo}/actions/runs/{number}/artifacts/{id}/delete",
            post(artifact_delete),
        )
        .route("/{owner}/{repo}/actions/workflows/{file}/badge.svg", get(badge))
}

// ---------------------------------------------------------------------------------------------------
// Status display

fn status_class(status: Status) -> &'static str {
    status.as_str()
}

fn status_icon(status: Status) -> &'static str {
    match status {
        Status::Success => "circle-check",
        Status::Failure => "circle-x",
        Status::Running => "loader-circle",
        Status::Waiting | Status::Blocked => "clock",
        Status::Cancelled => "x",
        Status::Skipped => "minus",
    }
}

fn status_label(status: Status) -> String {
    i18n::t(&format!("actions.status_{}", status.as_str())).into_owned()
}

fn event_label(event: &str) -> String {
    match event {
        "push" => i18n::t("actions.event_push").into_owned(),
        "pull_request" => i18n::t("actions.event_pull_request").into_owned(),
        other => other.to_owned(),
    }
}

fn short_ref(git_ref: &str) -> String {
    git_ref
        .strip_prefix("refs/heads/")
        .or_else(|| git_ref.strip_prefix("refs/tags/"))
        .unwrap_or(git_ref)
        .to_owned()
}

// ---------------------------------------------------------------------------------------------------
// ANSI colours

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Style {
    fg: Option<u8>,
    bg: Option<u8>,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
}

impl Style {
    fn is_plain(self) -> bool {
        self == Style::default()
    }

    fn classes(self) -> String {
        let mut out = Vec::new();
        if let Some(fg) = self.fg {
            out.push(format!("ansi-f{fg}"));
        }
        if let Some(bg) = self.bg {
            out.push(format!("ansi-b{bg}"));
        }
        for (on, class) in [
            (self.bold, "ansi-bold"),
            (self.dim, "ansi-dim"),
            (self.italic, "ansi-it"),
            (self.underline, "ansi-ul"),
        ] {
            if on {
                out.push(class.to_owned());
            }
        }
        out.join(" ")
    }

    /// Applies the parameters of one `ESC [ ... m` sequence.
    fn apply(&mut self, params: &str) {
        let numbers: Vec<u32> = if params.is_empty() {
            vec![0]
        } else {
            params.split([';', ':']).map(|p| p.parse().unwrap_or(0)).collect()
        };
        let mut i = 0;
        while i < numbers.len() {
            match numbers[i] {
                0 => *self = Style::default(),
                1 => self.bold = true,
                2 => self.dim = true,
                3 => self.italic = true,
                4 => self.underline = true,
                22 => {
                    self.bold = false;
                    self.dim = false;
                }
                23 => self.italic = false,
                24 => self.underline = false,
                n @ 30..=37 => self.fg = Some((n - 30) as u8),
                39 => self.fg = None,
                n @ 40..=47 => self.bg = Some((n - 40) as u8),
                49 => self.bg = None,
                n @ 90..=97 => self.fg = Some((n - 90 + 8) as u8),
                n @ 100..=107 => self.bg = Some((n - 100 + 8) as u8),
                n @ (38 | 48) => {
                    // 38;5;N (palette) or 38;2;R;G;B: the first 16 colours are classes, the rest is skipped.
                    let color = match numbers.get(i + 1) {
                        Some(5) => {
                            let value = numbers.get(i + 2).copied();
                            i += 2;
                            value.filter(|v| *v < 16).map(|v| v as u8)
                        }
                        Some(2) => {
                            i += 4;
                            None
                        }
                        _ => None,
                    };
                    if n == 38 {
                        self.fg = color;
                    } else {
                        self.bg = color;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

fn escape_into(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
}

/// The HTML of one log line: text escaped, colours and weights from the SGR sequences as classes, every
/// other escape sequence and control character dropped.
pub(crate) fn ansi_html(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + 16);
    let mut style = Style::default();
    let mut text = String::new();
    let flush = |out: &mut String, text: &mut String, style: Style| {
        if text.is_empty() {
            return;
        }
        if style.is_plain() {
            escape_into(out, text);
        } else {
            out.push_str("<span class=\"");
            out.push_str(&style.classes());
            out.push_str("\">");
            escape_into(out, text);
            out.push_str("</span>");
        }
        text.clear();
    };
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    let mut params = String::new();
                    let mut final_byte = None;
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            final_byte = Some(next);
                            break;
                        }
                        params.push(next);
                    }
                    if final_byte == Some('m') {
                        flush(&mut out, &mut text, style);
                        style.apply(&params);
                    }
                }
                Some(']') => {
                    // An operating system command ends with BEL or ESC \.
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\u{7}' {
                            break;
                        }
                        if next == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\t' => text.push('\t'),
            c if c.is_control() => {}
            c => text.push(c),
        }
    }
    flush(&mut out, &mut text, style);
    out
}

fn line_html(line: &LogLine) -> String {
    format!(
        "<div class=\"log-line\" id=\"L{n}\"><a class=\"log-n\" href=\"#L{n}\">{shown}</a><span class=\"log-t\">{text}</span></div>",
        n = line.line,
        shown = line.line + 1,
        text = ansi_html(&line.text)
    )
}

/// The id of the step a line belongs to: the step whose range holds it, else the last step that started at
/// or before it; lines before any step go to `step-pre`.
fn step_of(steps: &[Step], line: i64) -> String {
    let ranges: Vec<StepRange> = steps
        .iter()
        .map(|s| StepRange {
            position: s.position,
            index: s.log_index,
            length: s.log_length,
            started: s.log_length > 0 || !matches!(s.status, Status::Waiting | Status::Blocked),
        })
        .collect();
    range_of(&ranges, line)
}

struct StepRange {
    position: i64,
    index: i64,
    length: i64,
    started: bool,
}

fn range_of(steps: &[StepRange], line: i64) -> String {
    let exact = steps
        .iter()
        .filter(|s| s.started)
        .rfind(|s| s.length > 0 && s.index <= line && line < s.index + s.length);
    let found = exact.or_else(|| steps.iter().filter(|s| s.started).rfind(|s| s.index <= line));
    found.map_or_else(|| "step-pre".to_owned(), |s| format!("step-{}", s.position))
}

/// The lines as HTML, grouped by consecutive step.
fn group_lines(steps: &[Step], lines: &[LogLine]) -> Vec<(String, String)> {
    let mut groups: Vec<(String, String)> = Vec::new();
    for line in lines {
        let id = step_of(steps, line.line);
        let html = line_html(line);
        match groups.last_mut() {
            Some((last, text)) if *last == id => text.push_str(&html),
            _ => groups.push((id, html)),
        }
    }
    groups
}

// ---------------------------------------------------------------------------------------------------
// The list

struct RunItem {
    number: i64,
    title: String,
    workflow: String,
    status_class: &'static str,
    status_label: String,
    icon: &'static str,
    event_text: String,
    ref_text: String,
    commit: String,
    ago: String,
    url: String,
}

fn run_item(header: &RepoHeader, run: &Run) -> RunItem {
    RunItem {
        number: run.number,
        title: run.title.clone(),
        workflow: run.workflow_name.clone(),
        status_class: status_class(run.status),
        status_label: status_label(run.status),
        icon: status_icon(run.status),
        event_text: event_label(&run.event),
        ref_text: short_ref(&run.git_ref),
        commit: run.commit.chars().take(10).collect(),
        ago: i18n::ago(run.created_at.as_unix_millis() / 1000),
        url: header.path(&format!("/actions/runs/{}", run.number)),
    }
}

#[derive(Default, Deserialize)]
struct ListQuery {
    #[serde(default)]
    cursor: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    event: String,
}

#[derive(Template)]
#[template(path = "pages/actions/list.html")]
struct ListPage {
    shell: Shell,
    repo: RepoHeader,
    items: Vec<RunItem>,
    status: String,
    event: String,
    statuses: Vec<(&'static str, String)>,
    events: Vec<(&'static str, String)>,
    next_url: Option<String>,
}

const ALL_STATUSES: [Status; 7] = [
    Status::Blocked,
    Status::Waiting,
    Status::Running,
    Status::Success,
    Status::Failure,
    Status::Cancelled,
    Status::Skipped,
];

async fn list(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "actions", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let status = Status::parse(&query.status);
    let event = ["push", "pull_request"]
        .contains(&query.event.as_str())
        .then(|| query.event.clone());
    let request = match query.cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    };
    let page = match runs::list_runs(
        &ctx,
        viewer.actor(),
        header.repo_ref(),
        RunQuery {
            status,
            event: event.clone(),
            ..Default::default()
        },
        request,
    )
    .await
    {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let next_url = page.next_cursor.as_ref().map(|cursor| {
        let mut pairs = vec![("cursor", cursor.as_str())];
        if let Some(status) = status {
            pairs.push(("status", status.as_str()));
        }
        if let Some(event) = &event {
            pairs.push(("event", event.as_str()));
        }
        header.path(&format!(
            "/actions?{}",
            serde_urlencoded::to_string(pairs).unwrap_or_default()
        ))
    });
    let items = page.items.iter().map(|run| run_item(&header, run)).collect();
    render(&ListPage {
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        status: status.map(|s| s.as_str().to_owned()).unwrap_or_default(),
        event: event.clone().unwrap_or_default(),
        statuses: ALL_STATUSES
            .iter()
            .map(|s| (s.as_str(), status_label(*s)))
            .collect(),
        events: vec![
            ("push", event_label("push")),
            ("pull_request", event_label("pull_request")),
        ],
        repo: header,
        items,
        next_url,
    })
}

// ---------------------------------------------------------------------------------------------------
// One run

struct JobItem {
    id: i64,
    name: String,
    status_class: &'static str,
    status_label: String,
    icon: &'static str,
    attempt: Option<String>,
    url: String,
    selected: bool,
}

struct StepView {
    dom_id: String,
    name: String,
    status_class: &'static str,
    status_label: String,
    open: bool,
    html: String,
}

struct LogView {
    job_id: i64,
    name: String,
    status_class: &'static str,
    status_label: String,
    steps: Vec<StepView>,
    search: String,
    hits_text: Option<String>,
    more_url: Option<String>,
    clear_url: Option<String>,
    stream_url: Option<String>,
    next_line: i64,
    form_action: String,
}

#[derive(Template)]
#[template(path = "pages/actions/run.html")]
struct RunPage {
    shell: Shell,
    repo: RepoHeader,
    page_title: String,
    heading: String,
    title: String,
    status_class: &'static str,
    status_label: String,
    icon: &'static str,
    event_text: String,
    ref_text: String,
    commit: String,
    ago: String,
    needs_approval: bool,
    can_cancel: bool,
    can_rerun: bool,
    can_write: bool,
    csrf: String,
    cancel_url: String,
    rerun_url: String,
    approve_url: String,
    list_url: String,
    badge_path: String,
    jobs: Vec<JobItem>,
    log: Option<LogView>,
    artifacts: Vec<ArtifactItem>,
}

struct ArtifactItem {
    name: String,
    size: String,
    expires: String,
    download_url: String,
    delete_url: String,
}

#[derive(Default, Deserialize)]
struct RunQueryParams {
    #[serde(default)]
    job: Option<i64>,
    #[serde(default)]
    q: String,
    #[serde(default)]
    from: i64,
}

fn step_views(steps: &[Step], groups: Vec<(String, String)>, last_open: bool) -> Vec<StepView> {
    let mut views: Vec<StepView> = Vec::new();
    let take = |id: &str| -> String {
        let mut html = String::new();
        for (group, text) in &groups {
            if group == id {
                html.push_str(text);
            }
        }
        html
    };
    let pre = take("step-pre");
    if !pre.is_empty() {
        views.push(StepView {
            dom_id: "step-pre".to_owned(),
            name: i18n::t("actions.no_step").into_owned(),
            status_class: "none",
            status_label: String::new(),
            open: true,
            html: pre,
        });
    }
    let count = steps.len();
    for (index, step) in steps.iter().enumerate() {
        let dom_id = format!("step-{}", step.position);
        let html = take(&dom_id);
        let open =
            matches!(step.status, Status::Running | Status::Failure) || (last_open && index + 1 == count);
        views.push(StepView {
            dom_id,
            name: step.name.clone(),
            status_class: status_class(step.status),
            status_label: status_label(step.status),
            open,
            html,
        });
    }
    views
}

async fn run_page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, i64)>,
    Query(query): Query<RunQueryParams>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "actions", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let run = match runs::get_run(&ctx, viewer.actor(), header.repo_ref(), number).await {
        Ok(run) => run,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let selected: Option<&Job> = query
        .job
        .and_then(|id| run.jobs.iter().find(|j| j.id.get() == id))
        .or_else(|| run.jobs.first());
    let run_url = header.path(&format!("/actions/runs/{number}"));
    let jobs: Vec<JobItem> = run
        .jobs
        .iter()
        .map(|job| JobItem {
            id: job.id.get(),
            name: job.name.clone(),
            status_class: status_class(job.status),
            status_label: status_label(job.status),
            icon: status_icon(job.status),
            attempt: (job.attempt > 1).then(|| i18n::tf("actions.attempt", "n", &job.attempt.to_string())),
            url: format!("{run_url}?job={}", job.id.get()),
            selected: selected.is_some_and(|s| s.id == job.id),
        })
        .collect();
    let log = match selected {
        Some(job) => match log_view(&ctx, &viewer, &header, number, job, &query, &run_url).await {
            Ok(view) => Some(view),
            Err(error) => return repo_header::failure(&error, &path),
        },
        None => None,
    };
    let workflow_name = run
        .workflow_file
        .rsplit('/')
        .next()
        .unwrap_or(&run.workflow_file)
        .to_owned();
    let artifacts = match artifacts::list_run_artifacts(&ctx, viewer.actor(), header.repo_ref(), number).await
    {
        Ok(list) => list
            .into_iter()
            .map(|a| ArtifactItem {
                download_url: format!("{run_url}/artifacts/{}", a.id),
                delete_url: format!("{run_url}/artifacts/{}/delete", a.id),
                size: crate::code_pages::human_size(a.size.max(0) as u64),
                expires: i18n::tf(
                    "actions.artifact_expires",
                    "when",
                    &a.expires_at.to_string()[..10],
                ),
                name: a.name,
            })
            .collect(),
        Err(error) => return repo_header::failure(&error, &path),
    };
    render(&RunPage {
        artifacts,
        shell: Shell::new(&ctx, &viewer, &path, "").await,
        page_title: i18n::tf2(
            "actions.run_title",
            "workflow",
            &run.workflow_name,
            "number",
            &number.to_string(),
        ),
        heading: i18n::tf2(
            "actions.run_heading",
            "workflow",
            &run.workflow_name,
            "number",
            &number.to_string(),
        ),
        title: run.title.clone(),
        status_class: status_class(run.status),
        status_label: status_label(run.status),
        icon: status_icon(run.status),
        event_text: event_label(&run.event),
        ref_text: short_ref(&run.git_ref),
        commit: run.commit.chars().take(10).collect(),
        ago: i18n::ago(run.created_at.as_unix_millis() / 1000),
        needs_approval: run.need_approval,
        can_cancel: !run.status.is_done(),
        can_rerun: run.status.is_done(),
        can_write: header.can_write,
        csrf: viewer.csrf().as_str().to_owned(),
        cancel_url: format!("{run_url}/cancel"),
        rerun_url: format!("{run_url}/rerun"),
        approve_url: format!("{run_url}/approve"),
        list_url: header.path("/actions"),
        badge_path: header.path(&format!("/actions/workflows/{workflow_name}/badge.svg")),
        jobs,
        log,
        repo: header,
    })
}

async fn log_view(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    number: i64,
    job: &Job,
    query: &RunQueryParams,
    run_url: &str,
) -> Result<LogView, Error> {
    let searching = !query.q.trim().is_empty();
    let from = query.from.max(0);
    let log_query = if searching {
        LogQuery::Search {
            text: query.q.trim().to_owned(),
            from,
            limit: LINES_PER_PAGE,
        }
    } else {
        LogQuery::Range {
            from,
            limit: LINES_PER_PAGE,
        }
    };
    let JobLog {
        job: current,
        steps,
        lines,
        total,
        complete,
        ..
    } = logs::get_job_log(ctx, viewer.actor(), header.repo_ref(), number, job.id, log_query).await?;
    let next_line = lines.last().map_or(from, |l| l.line + 1);
    let hits_text = searching.then(|| {
        if lines.is_empty() {
            i18n::t("actions.no_hits").into_owned()
        } else {
            format!("{}: {}", i18n::t("actions.hit_count"), lines.len())
        }
    });
    let reached_end = !searching && next_line >= total;
    let more = if searching {
        lines.len() as u32 >= LINES_PER_PAGE
    } else {
        next_line < total
    };
    let mut link = vec![("job", job.id.get().to_string()), ("from", next_line.to_string())];
    if searching {
        link.push(("q", query.q.trim().to_owned()));
    }
    let more_url = more.then(|| {
        format!(
            "{run_url}?{}",
            serde_urlencoded::to_string(&link).unwrap_or_default()
        )
    });
    let live = !searching && reached_end && !complete;
    let stream_url = live.then(|| format!("{run_url}/jobs/{}/stream?from={next_line}", job.id.get()));
    let groups = group_lines(&steps, &lines);
    let last_open = !current.status.is_done();
    Ok(LogView {
        job_id: job.id.get(),
        name: current.name.clone(),
        status_class: status_class(current.status),
        status_label: status_label(current.status),
        steps: step_views(&steps, groups, last_open),
        search: query.q.trim().to_owned(),
        hits_text,
        more_url,
        clear_url: searching.then(|| format!("{run_url}?job={}", job.id.get())),
        stream_url,
        next_line,
        form_action: run_url.to_owned(),
    })
}

// ---------------------------------------------------------------------------------------------------
// The live log

/// The body of the stream: events produced by a task, ended when the browser leaves.
struct Events(tokio::sync::mpsc::Receiver<Result<Bytes, Infallible>>);

impl futures_core::Stream for Events {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

fn step_json(steps: &[Step]) -> serde_json::Value {
    serde_json::Value::Array(
        steps
            .iter()
            .map(|s| {
                serde_json::json!({
                    "id": format!("step-{}", s.position),
                    "name": s.name,
                    "status": status_class(s.status),
                    "label": status_label(s.status),
                    "open": matches!(s.status, Status::Running | Status::Failure),
                })
            })
            .collect(),
    )
}

fn event(name: &str, id: Option<i64>, data: &serde_json::Value) -> Bytes {
    let mut out = String::new();
    if let Some(id) = id {
        out.push_str(&format!("id: {id}\n"));
    }
    out.push_str(&format!("event: {name}\ndata: {data}\n\n"));
    Bytes::from(out)
}

#[derive(Default, Deserialize)]
struct StreamQuery {
    #[serde(default)]
    from: i64,
}

async fn stream(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number, job)): Path<(String, String, i64, i64)>,
    Query(query): Query<StreamQuery>,
    headers: HeaderMap,
) -> Response {
    let repo = RepoRef::name(owner, name);
    let job = ActionJobId::new(job);
    // After a reconnect the browser says where it stopped.
    let from = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(query.from)
        .max(0);
    let first = logs::get_job_log(
        &ctx,
        viewer.actor(),
        repo.clone(),
        number,
        job,
        LogQuery::Tail { count: 1 },
    )
    .await;
    if let Err(error) = first {
        return repo_header::failure(&error, "/");
    }
    let actor = viewer.actor().clone();
    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        let (mut next, mut idle, mut quiet) = (from, 0u32, 0u32);
        let mut last_steps = serde_json::Value::Null;
        loop {
            if sender.is_closed() || started.elapsed() > STREAM_MAX {
                return;
            }
            let got = logs::get_job_log(
                &ctx,
                &actor,
                repo.clone(),
                number,
                job,
                LogQuery::Range {
                    from: next,
                    limit: STREAM_BATCH,
                },
            )
            .await;
            let Ok(got) = got else { return };
            let steps = step_json(&got.steps);
            let steps_changed = steps != last_steps;
            if !got.lines.is_empty() || steps_changed {
                let full = got.lines.len() as u32 >= STREAM_BATCH;
                let groups: Vec<_> = group_lines(&got.steps, &got.lines)
                    .into_iter()
                    .map(|(step, html)| serde_json::json!({"step": step, "html": html}))
                    .collect();
                next = got.lines.last().map_or(next, |l| l.line + 1);
                let data = serde_json::json!({
                    "next": next,
                    "total": got.total,
                    "groups": groups,
                    "steps": steps,
                    "status": status_class(got.job.status),
                    "label": status_label(got.job.status),
                });
                last_steps = steps;
                if sender.send(Ok(event("lines", Some(next), &data))).await.is_err() {
                    return;
                }
                idle = 0;
                quiet = 0;
                if full {
                    continue;
                }
            } else {
                idle += 1;
                quiet += 1;
            }
            if got.job.status.is_done() && (got.complete || idle >= 6) {
                let data = serde_json::json!({
                    "status": status_class(got.job.status),
                    "label": status_label(got.job.status),
                    "text": i18n::t("actions.live_ended"),
                });
                let _ = sender.send(Ok(event("done", None, &data))).await;
                return;
            }
            if quiet >= PING_EVERY {
                quiet = 0;
                if sender.send(Ok(Bytes::from_static(b": ping\n\n"))).await.is_err() {
                    return;
                }
            }
            tokio::time::sleep(POLL).await;
        }
    });
    let mut response = Response::new(Body::from_stream(Events(receiver)));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

// ---------------------------------------------------------------------------------------------------
// Commands

enum Command {
    Cancel,
    Rerun,
    Approve,
}

async fn command(
    ctx: Ctx,
    user: SignedInUser,
    owner: String,
    name: String,
    number: i64,
    command: Command,
) -> Response {
    let repo = RepoRef::name(owner.clone(), name.clone());
    let back = format!("/{owner}/{name}/actions/runs/{number}");
    let result = match command {
        Command::Cancel => runs::cancel_run(&ctx, user.actor(), repo, number).await,
        Command::Rerun => runs::rerun(&ctx, user.actor(), repo, number).await,
        Command::Approve => runs::approve_run(&ctx, user.actor(), repo, number).await,
    };
    match result {
        Ok(_) => Redirect::to(&back).into_response(),
        // A run that is not in the state the button needs: show the run as it is.
        Err(Error::Conflict { .. }) => Redirect::to(&back).into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

async fn cancel(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Response {
    command(ctx, user, owner, name, number, Command::Cancel).await
}

async fn rerun(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Response {
    command(ctx, user, owner, name, number, Command::Rerun).await
}

async fn approve(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, i64)>,
) -> Response {
    command(ctx, user, owner, name, number, Command::Approve).await
}

// ---------------------------------------------------------------------------------------------------
// Artifacts

async fn artifact_download(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
) -> Response {
    let repo = RepoRef::name(owner.clone(), name.clone());
    let back = format!("/{owner}/{name}/actions/runs/{number}");
    match artifacts::download_artifact(&ctx, viewer.actor(), repo, id).await {
        Ok((artifact, content)) if artifact.run_number == number => {
            let size = content.size;
            let mut response = crate::security::user_content_response(
                "application/zip",
                Some(&format!("{}.zip", artifact.name)),
                true,
                Body::from_stream(content.into_stream()),
            );
            if let Ok(value) = HeaderValue::from_str(&size.to_string()) {
                response.headers_mut().insert(header::CONTENT_LENGTH, value);
            }
            response
        }
        Ok(_) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

async fn artifact_delete(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
) -> Response {
    let repo = RepoRef::name(owner.clone(), name.clone());
    let back = format!("/{owner}/{name}/actions/runs/{number}");
    match artifacts::delete_artifact(&ctx, user.actor(), repo, id).await {
        Ok(()) | Err(Error::NotFound) => Redirect::to(&back).into_response(),
        Err(error) => repo_header::failure(&error, &back),
    }
}

// ---------------------------------------------------------------------------------------------------
// The badge

#[derive(Default, Deserialize)]
struct BadgeQuery {
    #[serde(default)]
    branch: String,
}

fn badge_text(status: Option<Status>) -> (&'static str, &'static str) {
    match status {
        Some(Status::Success) => ("passing", "#2da44e"),
        Some(Status::Failure) => ("failing", "#cf222e"),
        Some(Status::Running) => ("running", "#bf8700"),
        Some(Status::Waiting | Status::Blocked) => ("pending", "#8c959f"),
        Some(Status::Cancelled) => ("cancelled", "#8c959f"),
        Some(Status::Skipped) => ("skipped", "#8c959f"),
        None => ("no runs", "#8c959f"),
    }
}

/// An SVG badge: the workflow's file name and its state.
pub(crate) fn badge_svg(label: &str, status: Option<Status>) -> String {
    let (text, color) = badge_text(status);
    let width = |s: &str| 12 + s.chars().count() as u32 * 7;
    let (lw, rw) = (width(label), width(text));
    let mut safe = String::new();
    escape_into(&mut safe, label);
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{total}\" height=\"20\" role=\"img\" aria-label=\"{safe}: {text}\">\
<rect width=\"{lw}\" height=\"20\" fill=\"#555\"/><rect x=\"{lw}\" width=\"{rw}\" height=\"20\" fill=\"{color}\"/>\
<g fill=\"#fff\" font-family=\"Verdana,DejaVu Sans,sans-serif\" font-size=\"11\" text-anchor=\"middle\">\
<text x=\"{lx}\" y=\"14\">{safe}</text><text x=\"{rx}\" y=\"14\">{text}</text></g></svg>",
        total = lw + rw,
        lx = lw / 2,
        rx = lw + rw / 2,
    )
}

async fn badge(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, file)): Path<(String, String, String)>,
    Query(query): Query<BadgeQuery>,
) -> Response {
    let branch = (!query.branch.is_empty()).then_some(query.branch.as_str());
    match runs::latest_status(&ctx, viewer.actor(), RepoRef::name(owner, name), &file, branch).await {
        Ok(status) => {
            let mut response = Response::new(Body::from(badge_svg(&file, status)));
            let headers = response.headers_mut();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"));
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            response
        }
        Err(Error::NotFound | Error::Forbidden | Error::Unauthenticated) => {
            StatusCode::NOT_FOUND.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_colours_become_classes_and_text_is_escaped() {
        assert_eq!(ansi_html("plain <b>"), "plain &lt;b&gt;");
        assert_eq!(
            ansi_html("\u{1b}[31merror\u{1b}[0m done"),
            "<span class=\"ansi-f1\">error</span> done"
        );
        assert_eq!(
            ansi_html("\u{1b}[1;92mok\u{1b}[22m x\u{1b}[39m"),
            "<span class=\"ansi-f10 ansi-bold\">ok</span><span class=\"ansi-f10\"> x</span>"
        );
        assert_eq!(
            ansi_html("\u{1b}[38;5;9mred\u{1b}[48;2;1;2;3mx\u{1b}[0m"),
            "<span class=\"ansi-f9\">red</span><span class=\"ansi-f9\">x</span>"
        );
        // Other sequences and control characters are dropped; nothing of the input becomes markup.
        assert_eq!(ansi_html("a\u{1b}[2Kb\r\u{7}c\u{1b}]0;title\u{7}d"), "abcd");
        assert_eq!(
            ansi_html("\u{1b}[31m<script>\u{1b}[0m"),
            "<span class=\"ansi-f1\">&lt;script&gt;</span>"
        );
        assert_eq!(ansi_html("\u{1b}[31m"), "");
    }

    #[test]
    fn lines_belong_to_the_step_that_holds_them() {
        let step = |position, index, length, started| StepRange {
            position,
            index,
            length,
            started,
        };
        let steps = [
            step(0, 0, 2, true),
            step(1, 2, 3, true),
            step(2, 5, 0, true),
            step(3, 0, 0, false),
        ];
        assert_eq!(range_of(&steps, 0), "step-0");
        assert_eq!(range_of(&steps, 1), "step-0");
        assert_eq!(range_of(&steps, 2), "step-1");
        assert_eq!(range_of(&steps, 4), "step-1");
        assert_eq!(
            range_of(&steps, 5),
            "step-2",
            "the running step has no length yet"
        );
        assert_eq!(range_of(&steps, 40), "step-2");
        assert_eq!(range_of(&[], 3), "step-pre");
    }

    #[test]
    fn the_badge_escapes_the_label() {
        let svg = badge_svg("a<b>.yml", Some(Status::Success));
        assert!(svg.contains("a&lt;b&gt;.yml") && svg.contains("passing"));
        assert!(!svg.contains("<b>"));
    }
}
