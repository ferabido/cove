//! The blame view (E07.26): `/{owner}/{repo}/blame/{branch|tag|commit}/{ref}/{path}`, on `code::blame_file`.
//!
//! - **Grouped by commit**: a run of lines from one commit shares one info cell (`rowspan`) with the short id,
//!   the summary, the author and the age, and the link "Blame before this change". A rendered run is cut at the
//!   end of a window (the next window starts a new cell for the rest of the run).
//! - **Age colouring**: the info cell of a run has a class `age-1` (a week or less) to `age-6` (older than three
//!   years), absolute bands against the clock of the server, coloured by `css/code/history.css`.
//! - **Blame before this change** is the route `/{owner}/{repo}/blame/-/before/{sha}?path=..&line=..`: it asks
//!   for the first parent of the line's commit and redirects to the blame of that commit (at the path the commit
//!   knew the lines under), at the page that holds the line number. A root commit (the lines may be older) has
//!   no link; a file that did not exist at the parent is a 404.
//! - **Streaming.** The page is a streamed response: the first window of [`WINDOW`] lines is blamed before the
//!   response starts (so errors are real status codes and the head can say how many lines the file has); the
//!   rest of the page, up to [`PAGE_LINES`] lines, follows window by window as the client reads, and the page
//!   ends with a link to the next page (`?from=`) when the file goes on. Highlighting is per window (a
//!   construct that spans a window boundary may be coloured plain). Without script the browser just renders what
//!   arrives. A window failing mid-stream appends a note and aborts the response (it is then never cached).
//! - **Cancelled when the client leaves**: the response body is a stream that owns the pending service call;
//!   when the connection closes the body is dropped, the call's future is dropped with it and the library
//!   work is cancelled by its token (the executor's drop guard, `cove_git::executor`). Each window is one
//!   service call under the service's own 10 s limit (and the request deadline, when one is set).
//! - **Limits**: a file over 16 MiB (`MAX_LINE_SCAN_BYTES`), a binary file and an LFS pointer get a note
//!   instead of a blame. `?w=1` ignores white space changes.
//! - A page answers `304` for an unchanged tip like the other code pages.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use askama::Template;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::Viewer;
use cove_core::code::{
    self, Blame, BlameFile, ContentKind, EntryKind, GetCommit, MAX_BLAME_LINES, MAX_LINE_SCAN_BYTES, ReadFile,
};
use cove_core::repos::RepoRef;
use cove_core::{Actor, Ctx, Error};
use futures_core::Stream;
use serde::Deserialize;

use super::file::{HIGHLIGHTER, human_size};
use super::{
    CodeHeader, CodeTarget, RefKind, conditional, enc_path, etag, finish, not_found, page_key, request_uri,
    resolve_target,
};
use crate::i18n::{self, Locale};
use crate::pages::repo_header::{self, RepoHeader};
use crate::pages::shell::Shell;
use crate::render;

/// Lines blamed (and sent) per step.
pub(crate) const WINDOW: usize = 400;
/// Lines of one page of the view; the next page is `?from=`.
pub(crate) const PAGE_LINES: usize = 4000;

const ROWS_MARK: &str = "<!--@blame-rows-->";
const END_MARK: &str = "<!--@blame-end-->";

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/blame/-/before/{sha}", get(before))
        .route("/{owner}/{repo}/blame/{*rest}", get(page))
}

#[derive(Default, Deserialize)]
struct BlameQuery {
    /// The first line of the page (1-based).
    #[serde(default)]
    from: String,
    /// `1`: ignore changes in white space.
    #[serde(default)]
    w: String,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// HTML-escapes text for element content and quoted attributes.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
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
    out
}

/// The age band of a commit time, `1` (newest) to `6`.
pub(crate) fn age_class(time: Option<i64>, now: i64) -> u8 {
    let Some(time) = time else { return 6 };
    let days = now.saturating_sub(time) / 86_400;
    match days {
        ..=7 => 1,
        8..=30 => 2,
        31..=90 => 3,
        91..=365 => 4,
        366..=1095 => 5,
        _ => 6,
    }
}

/// What the rows link to.
#[derive(Clone)]
struct Links {
    owner: String,
    repo: String,
    sprite: String,
}

/// Everything a window needs, owned (the stream outlives the handler).
#[derive(Clone)]
struct Job {
    ctx: Ctx,
    actor: Actor,
    repo: RepoRef,
    commit: String,
    path: String,
    file_name: String,
    ignore_whitespace: bool,
    links: Links,
    locale: Locale,
    /// The next line to blame, and the last of the page.
    next: usize,
    last: usize,
    /// The page does not reach the end of the file: the line the next page starts at.
    continue_from: Option<usize>,
    /// The page's tail: the end of the table (up to the end marker) and everything after it.
    closing: String,
    rest: String,
}

impl Job {
    /// Blames the window at `self.next` and renders its rows; returns the HTML and the last line done.
    async fn window(&self) -> Result<(String, usize, Blame), Error> {
        let end = (self.next + WINDOW - 1)
            .min(self.last)
            .min(self.next + MAX_BLAME_LINES - 1);
        let mut input = BlameFile::new(self.repo.clone(), Some(self.commit.clone()), &self.path);
        input.start_line = Some(self.next);
        input.end_line = Some(end);
        input.ignore_whitespace = self.ignore_whitespace;
        let blame = code::blame_file(&self.ctx, &self.actor, input).await?;
        let Some((first, last)) = blame.range else {
            return Ok((String::new(), self.next, blame));
        };
        let text: String = blame
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let name = self.file_name.clone();
        let highlighted =
            tokio::task::spawn_blocking(move || HIGHLIGHTER.highlight(None, Some(&name), &text))
                .await
                .map_err(|_| Error::Internal)?;
        let html: Vec<&str> = highlighted.lines().collect();
        let rows = i18n::in_locale(self.locale, || {
            rows_html(&self.links, &blame, first, &html, now())
        });
        Ok((rows, last, blame))
    }
}

/// The rows of one window.
fn rows_html(links: &Links, blame: &Blame, first: usize, code: &[&str], now: i64) -> String {
    let mut out = String::with_capacity(blame.lines.len() * 160);
    let line_label = i18n::t("blame.line_label");
    for hunk in &blame.hunks {
        let summary = blame.commits.iter().find(|c| c.id == hunk.commit);
        let from = hunk.start_line.max(first);
        let to = (hunk.start_line + hunk.lines - 1).min(first + blame.lines.len() - 1);
        if to < from {
            continue;
        }
        let rows = to - from + 1;
        let short: String = hunk.commit.chars().take(8).collect();
        let time = summary.and_then(|c| c.time);
        let commit_url = format!("/{}/{}/commit/{}", links.owner, links.repo, hunk.commit);
        let when = time.map(i18n::ago).unwrap_or_default();
        let when_title = time.map(i18n::datetime).unwrap_or_default();
        let text = summary.map_or("", |c| c.summary.as_str());
        let author = summary.map_or("", |c| c.author.as_str());
        let age = age_class(time, now);
        for (index, n) in (from..=to).enumerate() {
            out.push_str(&format!(
                "<tr id=\"L{n}\" class=\"blame-row\" data-commit=\"{}\">",
                hunk.commit
            ));
            if index == 0 {
                let line_in_commit = hunk.original_start_line + (from - hunk.start_line);
                let before = if hunk.boundary {
                    format!(
                        "<span class=\"badge blame-root\">{}</span>",
                        escape(&i18n::t("blame.root"))
                    )
                } else {
                    let query = serde_urlencoded::to_string([
                        ("path", hunk.original_path.as_str()),
                        ("line", &line_in_commit.to_string()),
                    ])
                    .unwrap_or_default();
                    let label = escape(&i18n::t("blame.before"));
                    format!(
                        "<a class=\"blame-before\" href=\"/{}/{}/blame/-/before/{}?{}\" title=\"{label}\" aria-label=\"{label}\"><svg class=\"icon icon-sm\" aria-hidden=\"true\"><use href=\"{}#i-history\"></use></svg></a>",
                        links.owner,
                        links.repo,
                        hunk.commit,
                        escape(&query),
                        links.sprite
                    )
                };
                out.push_str(&format!(
                    "<td class=\"blame-info age-{age}\" rowspan=\"{rows}\"><a class=\"blame-sha\" href=\"{commit_url}\">{short}</a> <span class=\"blame-summary\" title=\"{summary}\">{summary}</span><span class=\"blame-meta muted\">{author} · <time title=\"{when_title}\">{when}</time></span>{before}</td>",
                    summary = escape(text),
                    author = escape(author),
                    when = escape(&when),
                    when_title = escape(&when_title),
                ));
            }
            let html = code
                .get(n - first)
                .map_or_else(String::new, |line| (*line).to_owned());
            out.push_str(&format!(
                "<td class=\"ln\"><a href=\"#L{n}\" data-line=\"{n}\" aria-label=\"{}\"></a></td><td class=\"lc\"><code>{html}</code></td></tr>",
                escape(&line_label.replace("{n}", &n.to_string())),
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------------
// The streamed body

/// What the stream does next.
enum Phase {
    /// Blame and send the window at `job.next`.
    Rows(Box<Job>),
    /// Send the end of the page: the closing of the table, the link to the next page, the page's tail.
    End(Box<Job>),
    /// A window failed: abort the response (after its note was sent).
    Abort,
}

type Chunk = Result<Bytes, std::io::Error>;

struct Step {
    chunk: Option<Chunk>,
    next: Option<Phase>,
}

async fn step(phase: Phase) -> Step {
    match phase {
        Phase::Abort => Step {
            chunk: Some(Err(std::io::Error::other("a window of the blame view failed"))),
            next: None,
        },
        Phase::End(job) => Step {
            chunk: Some(Ok(Bytes::from(end_html(&job)))),
            next: None,
        },
        Phase::Rows(mut job) => match job.window().await {
            Ok((rows, last, _)) => {
                job.next = last + 1;
                let next = if job.next > job.last || rows.is_empty() {
                    Phase::End(job)
                } else {
                    Phase::Rows(job)
                };
                Step {
                    chunk: Some(Ok(Bytes::from(rows))),
                    next: Some(next),
                }
            }
            Err(error) => {
                // A note, then an aborted response: the browser shows what came, a cache keeps nothing.
                tracing::warn!(%error, "a window of the blame view failed");
                let note = i18n::in_locale(job.locale, || {
                    format!(
                        "<tr class=\"blame-error\"><td colspan=\"3\" role=\"alert\">{}</td></tr></tbody></table></div>",
                        escape(&i18n::error_message(i18n::current(), &error))
                    )
                });
                Step {
                    chunk: Some(Ok(Bytes::from(note))),
                    next: Some(Phase::Abort),
                }
            }
        },
    }
}

/// The closing of the table, the link to the next page of a long file, and the tail of the page.
fn end_html(job: &Job) -> String {
    let more = job.continue_from.map(|from| {
        i18n::in_locale(job.locale, || {
            let mut pairs = vec![("from", from.to_string())];
            if job.ignore_whitespace {
                pairs.push(("w", "1".to_owned()));
            }
            let query = serde_urlencoded::to_string(pairs).unwrap_or_default();
            format!(
                "<p class=\"box-body blame-more\" id=\"blame-more\"><a class=\"btn btn-sm\" id=\"blame-next\" href=\"?{}\">{}</a></p>",
                escape(&query),
                escape(&i18n::tf("blame.next_page", "n", &from.to_string()))
            )
        })
    });
    format!("{}{}{}", job.closing, more.unwrap_or_default(), job.rest)
}

/// The body of the page: the head and the first window at once, the following windows as they are read.
/// It owns the pending service call, so dropping the body (the client left) cancels the library work.
struct Rows {
    queue: VecDeque<Chunk>,
    fut: Option<Pin<Box<dyn Future<Output = Step> + Send>>>,
    state: Option<Phase>,
}

impl Stream for Rows {
    type Item = Chunk;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Chunk>> {
        let this = &mut *self;
        loop {
            if let Some(chunk) = this.queue.pop_front() {
                return Poll::Ready(Some(chunk));
            }
            if let Some(fut) = this.fut.as_mut() {
                match fut.as_mut().poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(out) => {
                        this.fut = None;
                        this.state = out.next;
                        if let Some(chunk) = out.chunk {
                            this.queue.push_back(chunk);
                        }
                    }
                }
                continue;
            }
            match this.state.take() {
                Some(phase) => this.fut = Some(Box::pin(step(phase))),
                None => return Poll::Ready(None),
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// The page

#[derive(Template)]
#[template(path = "pages/code/blame.html")]
struct BlamePage {
    shell: Shell,
    repo: RepoHeader,
    code: CodeHeader,
    title: String,
    name: String,
    size: String,
    lines: String,
    /// Why there is no blame (binary, too large, empty, LFS).
    note: Option<String>,
    src_url: String,
    raw_url: String,
    history_url: String,
    permalink: Option<String>,
    ws: bool,
    ws_url: String,
    prev_url: Option<String>,
    rows_mark: &'static str,
    end_mark: &'static str,
}

fn page_link(target: &CodeTarget, from: usize, ws: bool) -> String {
    let mut pairs = Vec::new();
    if from > 1 {
        pairs.push(("from", from.to_string()));
    }
    if ws {
        pairs.push(("w", "1".to_owned()));
    }
    let base = target.blame_url(&target.path);
    if pairs.is_empty() {
        base
    } else {
        format!(
            "{base}?{}",
            serde_urlencoded::to_string(pairs).unwrap_or_default()
        )
    }
}

async fn page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, rest)): Path<(String, String, String)>,
    Query(query): Query<BlameQuery>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let target = match resolve_target(&ctx, &viewer, header, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    if target.path.is_empty() {
        return not_found();
    }
    let shell = Shell::new(&ctx, &viewer, &uri, "").await;
    let key = page_key(&shell, &target.header, &uri);
    let tag = etag(&key, &target.revision.commit);
    if let Some(response) = conditional(&headers, &tag) {
        return response;
    }
    let from: usize = query.from.trim().parse().ok().filter(|n| *n >= 1).unwrap_or(1);
    let ws = query.w == "1";
    let commit = target.revision.commit.clone();

    let stat = match code::stat_path(
        &ctx,
        viewer.actor(),
        target.repo.clone(),
        Some(&commit),
        &target.path,
    )
    .await
    {
        Ok(stat) => stat,
        Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    if !matches!(stat.kind, EntryKind::File | EntryKind::Executable) {
        return not_found();
    }
    let file_name = target.path.rsplit('/').next().unwrap_or(&target.path).to_owned();
    let mut view = BlamePage {
        shell,
        repo: target.header.clone(),
        code: CodeHeader::new(&target, false),
        title: i18n::tf2(
            "blame.title",
            "path",
            &target.path,
            "repo",
            &format!("{}/{}", target.header.owner, target.header.name),
        ),
        name: file_name.clone(),
        size: human_size(stat.size),
        lines: String::new(),
        note: None,
        src_url: target.src_url(&target.path),
        raw_url: target.raw_url(&target.path),
        history_url: target.commits_url(&target.path),
        permalink: (target.kind != RefKind::Commit)
            .then(|| target.url_at(RefKind::Commit, &commit, &target.path))
            .map(|url| url.replacen("/src/", "/blame/", 1)),
        ws,
        ws_url: page_link(&target, from, !ws),
        prev_url: (from > 1).then(|| page_link(&target, from.saturating_sub(PAGE_LINES).max(1), ws)),
        rows_mark: ROWS_MARK,
        end_mark: END_MARK,
    };

    // What cannot be blamed gets a note.
    let note = if stat.lfs.is_some() {
        Some(i18n::t("blame.lfs").into_owned())
    } else if stat.size > MAX_LINE_SCAN_BYTES {
        Some(i18n::tf("blame.too_large", "size", &human_size(stat.size)))
    } else {
        match code::read_file(
            &ctx,
            viewer.actor(),
            ReadFile {
                repo: target.repo.clone(),
                rev: Some(commit.clone()),
                path: target.path.clone(),
                lines: None,
                max_bytes: Some(8 * 1024),
            },
        )
        .await
        {
            Ok(content) if content.kind == ContentKind::Text => None,
            Ok(_) => Some(i18n::tf("blame.binary", "size", &human_size(stat.size))),
            Err(Error::Invalid { .. }) => Some(i18n::tf("blame.binary", "size", &human_size(stat.size))),
            Err(error) => return repo_header::failure(&error, &uri),
        }
    };
    if let Some(note) = note {
        view.note = Some(note);
        return finish(render(&view), Some(&tag));
    }

    // The first window decides the status: the file's size and the errors are known before the body starts.
    let mut job = Job {
        ctx: ctx.clone(),
        actor: viewer.actor().clone(),
        repo: target.repo.clone(),
        commit: commit.clone(),
        path: target.path.clone(),
        file_name,
        ignore_whitespace: ws,
        links: Links {
            owner: target.header.owner.clone(),
            repo: target.header.name.clone(),
            sprite: crate::assets::url("icons/sprite.svg"),
        },
        locale: i18n::current(),
        next: from,
        last: from + PAGE_LINES - 1,
        continue_from: None,
        closing: String::new(),
        rest: String::new(),
    };
    let (rows, done, first) = match job.window().await {
        Ok(result) => result,
        Err(Error::Invalid { .. }) => return not_found(),
        Err(Error::DeadlineExceeded) => {
            view.note = Some(i18n::t("history.too_slow").into_owned());
            let mut response = render(&view);
            *response.status_mut() = StatusCode::GATEWAY_TIMEOUT;
            return finish(response, None);
        }
        Err(error) => return repo_header::failure(&error, &uri),
    };
    let total = first.total_lines;
    view.lines = i18n::tn("code.lines", i64::try_from(total).unwrap_or(i64::MAX));
    if total == 0 {
        view.note = Some(i18n::t("code.empty").into_owned());
        return finish(render(&view), Some(&tag));
    }
    job.last = job.last.min(total);
    job.continue_from = (job.last < total).then_some(job.last + 1);
    job.next = done + 1;

    let html = match view.render() {
        Ok(html) => html,
        Err(error) => {
            tracing::error!(%error, "rendering the blame page failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // `ROWS_MARK` .. `END_MARK` is the table body; the rest is the page around it.
    let (Some((head, after)), true) = (html.split_once(ROWS_MARK), html.contains(END_MARK)) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let Some((closing, rest)) = after.split_once(END_MARK) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    job.closing = closing.to_owned();
    job.rest = rest.to_owned();
    let mut queue = VecDeque::new();
    queue.push_back(Ok(Bytes::from(format!("{head}{rows}"))));
    let state = if job.next > job.last {
        Phase::End(Box::new(job))
    } else {
        Phase::Rows(Box::new(job))
    };
    let body = Body::from_stream(Rows {
        queue,
        fut: None,
        state: Some(state),
    });
    let mut response = Response::new(body);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/html; charset=utf-8"),
    );
    finish(response, Some(&tag))
}

// ---------------------------------------------------------------------------------------------------
// Blame before this change

#[derive(Default, Deserialize)]
struct BeforeQuery {
    /// The path the commit knew the lines under.
    #[serde(default)]
    path: String,
    /// The line in the commit's version of the file.
    #[serde(default)]
    line: String,
}

/// `/blame/-/before/{sha}`: the blame at the first parent of `sha`, where the page holds `line`.
async fn before(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, sha)): Path<(String, String, String)>,
    Query(query): Query<BeforeQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let header = match repo_header::load(&ctx, &viewer, &owner, &name, "code", &uri).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    if sha.len() < 7 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) || query.path.is_empty() {
        return not_found();
    }
    let details = match code::get_commit(
        &ctx,
        viewer.actor(),
        GetCommit {
            repo: header.repo_ref(),
            rev: Some(sha.to_ascii_lowercase()),
            containing: false,
        },
    )
    .await
    {
        Ok(details) => details,
        Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    // A root commit has no "before".
    let Some(parent) = details.commit.parents.first().cloned() else {
        return not_found();
    };
    match code::stat_path(
        &ctx,
        viewer.actor(),
        header.repo_ref(),
        Some(&parent),
        &query.path,
    )
    .await
    {
        Ok(stat) if matches!(stat.kind, EntryKind::File | EntryKind::Executable) => {}
        Ok(_) | Err(Error::Invalid { .. }) => return not_found(),
        Err(error) => return repo_header::failure(&error, &uri),
    }
    let line: usize = query.line.trim().parse().ok().filter(|n| *n >= 1).unwrap_or(1);
    let from = (line - 1) / PAGE_LINES * PAGE_LINES + 1;
    let mut url = format!(
        "/{}/{}/blame/commit/{parent}/{}",
        header.owner,
        header.name,
        enc_path(&query.path)
    );
    if from > 1 {
        url.push_str(&format!("?from={from}"));
    }
    url.push_str(&format!("#L{line}"));
    Redirect::to(&url).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages_fall_into_bands() {
        let now = 10_000_000_000;
        let day = 86_400;
        assert_eq!(age_class(Some(now), now), 1);
        assert_eq!(age_class(Some(now - 7 * day), now), 1);
        assert_eq!(age_class(Some(now - 8 * day), now), 2);
        assert_eq!(age_class(Some(now - 31 * day), now), 3);
        assert_eq!(age_class(Some(now - 100 * day), now), 4);
        assert_eq!(age_class(Some(now - 400 * day), now), 5);
        assert_eq!(age_class(Some(now - 2000 * day), now), 6);
        assert_eq!(age_class(None, now), 6);
        assert_eq!(age_class(Some(now + day), now), 1);
    }
}
