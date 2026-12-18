//! Changing files in the browser (E07.28, E07.29): the editor, new files, uploads, delete and rename.
//!
//! | Route | What |
//! |---|---|
//! | `/{owner}/{repo}/_edit/branch/{ref}/{path}` | the editor: CodeMirror when the script runs, a plain text area otherwise |
//! | `/{owner}/{repo}/_new/branch/{ref}/{dir}` | a new file at a path typed in the form (`dir/` is prefilled) |
//! | `/{owner}/{repo}/_upload/branch/{ref}/{dir}` | several files into a directory, a plain `multipart/form-data` form (drag and drop with script) |
//! | `/{owner}/{repo}/_delete/branch/{ref}/{path}` | the confirmation and the commit that deletes the file |
//! | `/{owner}/{repo}/_rename/branch/{ref}/{path}` | the new path and the commit that moves the file |
//!
//! The URLs are the code pages' (`kind/ref/path`, the reference is found by the same longest-prefix rule),
//! but only branches can be changed. Every page is one commit through [`code_write::commit_files`]: the web
//! layer collects the form and shows what the service answers, it decides nothing. The service checks
//! write access, the protected-branch rules (M17) and the expected state of the file; the page offers to put
//! the change on a **new branch** instead (and then leads to the compare page, where the pull request is
//! opened), which is what a protected branch asks for.
//!
//! - An edit commits against the blob that was read (`ExpectedFile::Blob`): a file that changed meanwhile
//!   is a conflict shown on the form, with the typed text kept, never a silent overwrite. Pushes to other
//!   files of the branch do not matter.
//! - A browser sends the text area with `\r\n` line breaks; [`code_write::match_line_endings`] gives the
//!   file the endings it had.
//! - Only UTF-8 text files up to [`MAX_EDIT_BYTES`] are edited in the browser; for anything else the page
//!   says why and links to the raw file.
//! - The diff preview and the Markdown preview are script features (the preview of Markdown is the
//!   comment editor's endpoint); without script the form commits directly.

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Multipart, OriginalUri, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::code::{self, ContentKind, EntryKind, PathStat, ReadFile, TextEncoding};
use cove_core::code_write::{
    self, CommitFiles, CommitOutcome, ConflictReason, ExpectedFile, FileData, FileOp, PathConflict,
};
use cove_core::pulls;
use cove_core::{Ctx, Error};

use super::file::MAX_VIEW_BYTES;
use super::{CodeTarget, RefKind, enc_path, request_uri, resolve_target};
use crate::i18n;
use crate::pages::repo_header::{self, RepoHeader, unprocessable};
use crate::pages::shell::Shell;
use crate::render;

/// The largest file the editor opens, and so the largest text an edit form carries.
pub(crate) const MAX_EDIT_BYTES: u64 = MAX_VIEW_BYTES;
/// A form without files.
const MAX_FORM_BYTES: usize = 2 * 1024 * 1024;
/// The body of an upload: the service's limit of a commit plus the multipart framing.
const MAX_UPLOAD_BYTES: usize = code_write::MAX_COMMIT_BYTES + 1024 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/_edit/{*rest}", get(edit_page).post(edit_submit))
        .route("/{owner}/{repo}/_new/{*rest}", get(new_page).post(new_submit))
        .route(
            "/{owner}/{repo}/_delete/{*rest}",
            get(delete_page).post(delete_submit),
        )
        .route(
            "/{owner}/{repo}/_rename/{*rest}",
            get(rename_page).post(rename_submit),
        )
        .route(
            "/{owner}/{repo}/_upload/{*rest}",
            get(upload_page)
                .post(upload_submit)
                .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES)),
        )
}

// ---------------------------------------------------------------------------------------------------
// The links the file view and the tree offer

/// The URLs of the change pages for a branch the viewer may write to.
pub(crate) struct ChangeLinks {
    base: String,
}

impl ChangeLinks {
    /// `None` unless `target` is a branch, the viewer may write and the repository is not archived.
    pub(crate) fn of(target: &CodeTarget) -> Option<ChangeLinks> {
        // Someone who may not write proposes through their fork (E11.32): they get the pages too, when the
        // repository has pull requests.
        (target.kind == RefKind::Branch
            && (target.header.can_write || (target.header.signed_in && target.header.pulls_enabled))
            && !target.header.archived)
            .then(|| ChangeLinks {
                base: format!(
                    "/{}/{}/{{}}/branch/{}",
                    target.header.owner,
                    target.header.name,
                    enc_path(&target.ref_name)
                ),
            })
    }

    fn url(&self, action: &str, path: &str) -> String {
        let base = self.base.replace("{}", action);
        if path.is_empty() {
            base
        } else {
            format!("{base}/{}", enc_path(path))
        }
    }

    /// The editor of the file.
    pub(crate) fn edit(&self, path: &str) -> String {
        self.url("_edit", path)
    }

    /// The new-file form in the directory.
    pub(crate) fn new_file(&self, dir: &str) -> String {
        self.url("_new", dir)
    }

    /// The upload form for the directory.
    pub(crate) fn upload(&self, dir: &str) -> String {
        self.url("_upload", dir)
    }

    /// The delete confirmation of the file.
    pub(crate) fn delete(&self, path: &str) -> String {
        self.url("_delete", path)
    }

    /// The rename form of the file.
    pub(crate) fn rename(&self, path: &str) -> String {
        self.url("_rename", path)
    }
}

// ---------------------------------------------------------------------------------------------------
// The commit part of every form

/// The commit message, description and branch choice of a form.
#[derive(Clone, Default)]
pub(crate) struct CommitForm {
    pub(crate) message: String,
    pub(crate) description: String,
    /// The change goes on a new branch (and a pull request is the next step).
    pub(crate) new_branch_chosen: bool,
    pub(crate) new_branch: String,
    /// The branch the page is on.
    pub(crate) branch: String,
    /// The viewer may not write here: the change goes to their fork and a pull request opens (E11.32).
    pub(crate) propose: bool,
}

impl CommitForm {
    /// The empty form: the default message, committing directly, a suggested name for a new branch.
    fn fresh(target: &CodeTarget, user: &str, message: String) -> CommitForm {
        CommitForm {
            message,
            description: String::new(),
            new_branch_chosen: false,
            new_branch: format!("{user}-patch-1"),
            branch: target.ref_name.clone(),
            propose: !target.header.can_write,
        }
    }
}

/// The fields of a posted form, in order (a name may repeat).
struct Posted(Vec<(String, String)>);

impl Posted {
    fn parse(body: &[u8]) -> Option<Posted> {
        serde_urlencoded::from_bytes(body).ok().map(Posted)
    }

    fn get(&self, name: &str) -> &str {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map_or("", |(_, value)| value.as_str())
    }

    /// The commit part: an empty message becomes `default_message`.
    fn commit_form(&self, target: &CodeTarget, default_message: &str) -> CommitForm {
        let message = self.get("message").trim();
        CommitForm {
            message: if message.is_empty() {
                default_message.to_owned()
            } else {
                message.to_owned()
            },
            description: self.get("description").trim().to_owned(),
            new_branch_chosen: self.get("target") == "new",
            new_branch: self.get("new_branch").trim().to_owned(),
            branch: target.ref_name.clone(),
            propose: !target.header.can_write,
        }
    }
}

/// What a finished commit leads to.
enum Done {
    /// The change is on the branch: this page next.
    Direct,
    /// The change is on a new branch: the compare page, where the pull request is opened.
    NewBranch(String),
    /// The change was proposed through a fork: the pull request it opened (its number).
    Proposed(i64),
}

/// Commits `ops` as the form asks and answers the page to go to, or the messages for the form.
async fn commit(
    ctx: &Ctx,
    user: &SignedInUser,
    target: &CodeTarget,
    form: &CommitForm,
    ops: Vec<FileOp>,
) -> Result<Done, Vec<String>> {
    let message = if form.description.is_empty() {
        form.message.clone()
    } else {
        format!("{}\n\n{}", form.message, form.description)
    };
    if form.propose {
        let outcome = pulls::propose_change(
            ctx,
            user.actor(),
            pulls::ProposeChange {
                repo: target.repo.clone(),
                branch: Some(target.ref_name.clone()),
                new_branch: None,
                files: ops,
                message,
                title: None,
                body: None,
            },
        )
        .await;
        return match outcome {
            Ok(pulls::ProposeOutcome::Proposed(done)) => Ok(Done::Proposed(done.pull_request.issue.number)),
            Ok(pulls::ProposeOutcome::Conflicts(conflicts)) => {
                Err(conflicts.iter().map(conflict_text).collect())
            }
            Ok(_) => Err(vec![i18n::t("file_edit.refused").into_owned()]),
            Err(Error::Conflict { code }) if code == pulls::propose_codes::FORK_DIVERGED => {
                Err(vec![i18n::t("file_edit.fork_diverged").into_owned()])
            }
            Err(error) => Err(error_texts(&error, true)),
        };
    }
    let (branch, create_branch) = if form.new_branch_chosen {
        (form.new_branch.clone(), true)
    } else {
        (target.ref_name.clone(), false)
    };
    let input = CommitFiles {
        repo: target.repo.clone(),
        branch: branch.clone(),
        create_branch,
        start: create_branch.then(|| format!("refs/heads/{}", target.ref_name)),
        expected_tip: None,
        files: ops,
        message,
        signoff: false,
        allow_empty: false,
    };
    match code_write::commit_files(ctx, user.actor(), input).await {
        Ok(CommitOutcome::Committed(_)) if create_branch => Ok(Done::NewBranch(branch)),
        Ok(CommitOutcome::Committed(_)) => Ok(Done::Direct),
        Ok(CommitOutcome::Conflicts(conflicts)) => Err(conflicts.iter().map(conflict_text).collect()),
        Err(error) => Err(error_texts(&error, form.new_branch_chosen)),
    }
}

fn conflict_text(conflict: &PathConflict) -> String {
    let key = match conflict.reason {
        ConflictReason::InvalidPath => "file_edit.conflict_invalid_path",
        ConflictReason::Duplicate => "file_edit.conflict_duplicate",
        ConflictReason::AlreadyExists => "file_edit.conflict_exists",
        ConflictReason::NotFound => "file_edit.conflict_not_found",
        ConflictReason::Changed => "file_edit.conflict_changed",
        ConflictReason::NotAFile => "file_edit.conflict_not_a_file",
        ConflictReason::ParentNotADirectory => "file_edit.conflict_parent",
    };
    i18n::tf(key, "path", &conflict.path)
}

/// The texts of a refused service call, for the alert of the form.
fn error_texts(error: &Error, new_branch: bool) -> Vec<String> {
    let locale = i18n::current();
    match error {
        Error::Invalid { fields } => fields
            .iter()
            .map(|field| {
                let name = field.field.as_ref();
                let label = if name.starts_with("branch") {
                    i18n::t("file_edit.field_branch")
                } else if name == "message" {
                    i18n::t("file_edit.field_message")
                } else if name.contains("content") {
                    i18n::t("file_edit.field_content")
                } else if name.contains("path") || name.contains("to") || name.contains("from") {
                    i18n::t("file_edit.field_path")
                } else {
                    std::borrow::Cow::Owned(name.to_owned())
                };
                format!("{label}: {}", i18n::error_text(locale, field.code))
            })
            .collect(),
        Error::Forbidden if !new_branch => vec![i18n::t("file_edit.refused").into_owned()],
        other => vec![i18n::error_message(locale, other)],
    }
}

fn redirect_to(target: &CodeTarget, done: &Done, path: &str) -> Response {
    match done {
        Done::Proposed(number) => Redirect::to(&format!(
            "/{}/{}/pulls/{number}",
            target.header.owner, target.header.name
        ))
        .into_response(),
        Done::Direct => Redirect::to(&target.src_url(path)).into_response(),
        Done::NewBranch(branch) => Redirect::to(&format!(
            "/{}/{}/compare/{}...{}",
            target.header.owner,
            target.header.name,
            enc_path(&target.ref_name),
            enc_path(branch)
        ))
        .into_response(),
    }
}

// ---------------------------------------------------------------------------------------------------
// Preparing a request

/// The branch of the URL, when the viewer may change it, or the response to give instead.
async fn prepare(
    ctx: &Ctx,
    user: &SignedInUser,
    owner: &str,
    name: &str,
    rest: &str,
    uri: &str,
) -> Result<CodeTarget, Response> {
    let header = repo_header::load(ctx, user.viewer(), owner, name, "code", uri).await?;
    let target = resolve_target(ctx, user.viewer(), header, rest, uri).await?;
    if target.kind != RefKind::Branch {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    let may_propose = target.header.signed_in && target.header.pulls_enabled;
    if !(target.header.can_write || may_propose) || target.header.archived {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    Ok(target)
}

async fn shell(ctx: &Ctx, user: &SignedInUser, uri: &str) -> Shell {
    Shell::new(ctx, user.viewer(), uri, "").await
}

/// What the file at the path of `target` is, for the pages that need an existing file.
async fn stat_file(
    ctx: &Ctx,
    user: &SignedInUser,
    target: &CodeTarget,
    uri: &str,
) -> Result<PathStat, Response> {
    let stat = code::stat_path(
        ctx,
        user.actor(),
        target.repo.clone(),
        Some(&format!("refs/heads/{}", target.ref_name)),
        &target.path,
    )
    .await
    .map_err(|error| match error {
        Error::Invalid { .. } => StatusCode::NOT_FOUND.into_response(),
        other => repo_header::failure(&other, uri),
    })?;
    if !matches!(stat.kind, EntryKind::File | EntryKind::Executable) {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    Ok(stat)
}

/// The text of the file for the editor, or why it is not edited here.
enum Editable {
    Text(String),
    Not(&'static str),
}

async fn editable(
    ctx: &Ctx,
    user: &SignedInUser,
    target: &CodeTarget,
    stat: &PathStat,
) -> Result<Editable, Error> {
    if stat.lfs.is_some() {
        return Ok(Editable::Not("file_edit.not_lfs"));
    }
    if stat.size > MAX_EDIT_BYTES {
        return Ok(Editable::Not("file_edit.not_large"));
    }
    let read = ReadFile {
        repo: target.repo.clone(),
        rev: Some(format!("refs/heads/{}", target.ref_name)),
        path: stat.path.clone(),
        lines: None,
        max_bytes: Some(MAX_EDIT_BYTES),
    };
    let content = match code::read_file(ctx, user.actor(), read).await {
        Ok(content) => content,
        Err(Error::Invalid { .. }) => return Ok(Editable::Not("file_edit.not_text")),
        Err(error) => return Err(error),
    };
    if content.kind != ContentKind::Text || content.truncated {
        return Ok(Editable::Not("file_edit.not_text"));
    }
    if content.encoding != Some(TextEncoding::Utf8) {
        return Ok(Editable::Not("file_edit.not_utf8"));
    }
    Ok(Editable::Text(content.text.unwrap_or_default()))
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

/// A path typed in a form: no leading or trailing slashes or white space.
fn typed_path(text: &str) -> String {
    text.trim().trim_matches('/').to_owned()
}

fn failed(response: Response) -> Response {
    unprocessable(response, true)
}

// ---------------------------------------------------------------------------------------------------
// Edit

/// Renders the edit page with the policy that lets the editor's `<style>` elements carry this response's nonce.
fn render_edit(page: &EditPage) -> Response {
    let mut response = render(page);
    if !page.style_nonce.is_empty()
        && let Ok(value) = axum::http::HeaderValue::from_str(
            &crate::security::content_security_policy_with_style_nonce(&page.style_nonce),
        )
    {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_SECURITY_POLICY, value);
    }
    response
}

#[derive(Template)]
#[template(path = "pages/code/edit.html")]
struct EditPage {
    shell: Shell,
    repo: RepoHeader,
    heading: String,
    action: String,
    cancel_url: String,
    /// The path of the file being edited; for a new file the directory with a trailing slash.
    path: String,
    /// The path is typed in the form (new file).
    path_field: bool,
    content: String,
    /// The blob that was read.
    blob: String,
    /// The editor may offer the Markdown preview.
    markdown: bool,
    /// The language mode of the editor.
    language: String,
    /// The lazily loaded editor bundle.
    editor_src: String,
    /// The CSP nonce of this response for the `<style>` elements of the editor (empty: no nonce).
    style_nonce: String,
    /// Why the file cannot be edited here (the form is not shown).
    blocked: Option<String>,
    raw_url: String,
    commit: CommitForm,
    errors: Vec<String>,
    /// `owner/name`, for the Markdown preview.
    repo_full: String,
}

fn language_of(path: &str) -> &'static str {
    match file_name(path)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
    {
        Some(ext) => match ext.as_str() {
            "md" | "markdown" => "markdown",
            "js" | "mjs" | "cjs" | "jsx" => "javascript",
            "ts" | "tsx" => "typescript",
            "json" => "json",
            "css" => "css",
            "html" | "htm" => "html",
            "rs" => "rust",
            "py" => "python",
            "xml" | "svg" => "xml",
            "yml" | "yaml" => "yaml",
            "toml" => "toml",
            _ => "",
        },
        None => "",
    }
}

#[allow(clippy::too_many_arguments, reason = "the data of one template")]
fn edit_page_data(
    shell: Shell,
    target: &CodeTarget,
    links: &ChangeLinks,
    mode: &'static str,
    path: &str,
    content: String,
    blob: String,
    commit: CommitForm,
    errors: Vec<String>,
) -> EditPage {
    let editing = mode == "edit";
    let language = language_of(path);
    EditPage {
        shell,
        repo: target.header.clone(),
        heading: if editing {
            i18n::tf("file_edit.edit_heading", "path", path)
        } else {
            i18n::t("file_edit.new_heading").into_owned()
        },
        action: if editing {
            links.edit(path)
        } else {
            links.new_file(path.trim_end_matches('/'))
        },
        cancel_url: if editing {
            target.src_url(path)
        } else {
            target.src_url(path.trim_end_matches('/'))
        },
        path: path.to_owned(),
        path_field: !editing,
        content,
        blob,
        markdown: language == "markdown",
        language: language.to_owned(),
        editor_src: crate::assets::url("vendor/codemirror.js"),
        style_nonce: cove_core::random::csp_nonce().unwrap_or_default(),
        blocked: None,
        raw_url: if editing {
            target.raw_url(path)
        } else {
            String::new()
        },
        commit,
        errors,
        repo_full: format!("{}/{}", target.header.owner, target.header.name),
    }
}

async fn edit_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let stat = match stat_file(&ctx, &user, &target, &uri).await {
        Ok(stat) => stat,
        Err(response) => return response,
    };
    let shell = shell(&ctx, &user, &uri).await;
    let commit = CommitForm::fresh(
        &target,
        &shell_name(&shell),
        format!("Update {}", file_name(&target.path)),
    );
    let (content, blocked) = match editable(&ctx, &user, &target, &stat).await {
        Ok(Editable::Text(text)) => (text, None),
        Ok(Editable::Not(key)) => (String::new(), Some(i18n::t(key).into_owned())),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    let mut page = edit_page_data(
        shell,
        &target,
        &links,
        "edit",
        &target.path,
        content,
        stat.id.clone(),
        commit,
        Vec::new(),
    );
    page.blocked = blocked;
    render_edit(&page)
}

fn shell_name(shell: &Shell) -> String {
    shell.user.as_ref().map(|u| u.name.clone()).unwrap_or_default()
}

async fn edit_submit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Response {
    if body.len() > MAX_FORM_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(posted) = Posted::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let form = posted.commit_form(&target, &format!("Update {}", file_name(&target.path)));
    // The text the file has now, for its line endings; a file that is gone is a conflict of the commit.
    let original = match code::stat_path(
        &ctx,
        user.actor(),
        target.repo.clone(),
        Some(&format!("refs/heads/{}", target.ref_name)),
        &target.path,
    )
    .await
    {
        Ok(stat) => match editable(&ctx, &user, &target, &stat).await {
            Ok(Editable::Text(text)) => text,
            Ok(Editable::Not(_)) => return StatusCode::UNPROCESSABLE_ENTITY.into_response(),
            Err(error) => return repo_header::failure(&error, &uri),
        },
        Err(Error::Invalid { .. }) => String::new(),
        Err(error) => return repo_header::failure(&error, &uri),
    };
    let typed = posted.get("content");
    let blob = posted.get("blob").to_owned();
    let op = FileOp::Write {
        path: target.path.clone(),
        content: FileData::Text(code_write::match_line_endings(&original, typed)),
        mode: None,
        expect: ExpectedFile::Blob(blob.clone()),
    };
    match commit(&ctx, &user, &target, &form, vec![op]).await {
        Ok(done) => redirect_to(&target, &done, &target.path),
        Err(errors) => {
            let shell = shell(&ctx, &user, &uri).await;
            let page = edit_page_data(
                shell,
                &target,
                &links,
                "edit",
                &target.path,
                typed.to_owned(),
                blob,
                form,
                errors,
            );
            failed(render_edit(&page))
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// New file

async fn new_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let shell = shell(&ctx, &user, &uri).await;
    let commit = CommitForm::fresh(&target, &shell_name(&shell), "Create new file".to_owned());
    let start = if target.path.is_empty() {
        String::new()
    } else {
        format!("{}/", target.path)
    };
    render_edit(&edit_page_data(
        shell,
        &target,
        &links,
        "new",
        &start,
        String::new(),
        String::new(),
        commit,
        Vec::new(),
    ))
}

async fn new_submit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Response {
    if body.len() > MAX_FORM_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(posted) = Posted::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let typed_path_text = posted.get("path");
    let path = typed_path(typed_path_text);
    let default_message = format!("Create {}", file_name(&path));
    let form = posted.commit_form(&target, &default_message);
    let typed = posted.get("content");
    let op = FileOp::Write {
        path: path.clone(),
        content: FileData::Text(code_write::match_line_endings("", typed)),
        mode: None,
        expect: ExpectedFile::Absent,
    };
    let errors = if path.is_empty() || typed_path_text.trim().ends_with('/') {
        Err(vec![format!(
            "{}: {}",
            i18n::t("file_edit.field_path"),
            i18n::error_text(i18n::current(), cove_core::codes::INVALID)
        )])
    } else {
        commit(&ctx, &user, &target, &form, vec![op]).await
    };
    match errors {
        Ok(done) => redirect_to(&target, &done, &path),
        Err(errors) => {
            let shell = shell(&ctx, &user, &uri).await;
            let mut page = edit_page_data(
                shell,
                &target,
                &links,
                "new",
                &format!("{}/", target.path),
                typed.to_owned(),
                String::new(),
                form,
                errors,
            );
            page.path = typed_path_text.to_owned();
            failed(render_edit(&page))
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Delete and rename

#[derive(Template)]
#[template(path = "pages/code/file_change.html")]
struct ChangePage {
    shell: Shell,
    repo: RepoHeader,
    heading: String,
    intro: String,
    /// `delete` or `rename`.
    mode: &'static str,
    action: String,
    cancel_url: String,
    new_path: String,
    blob: String,
    submit_label: String,
    commit: CommitForm,
    errors: Vec<String>,
}

#[allow(clippy::too_many_arguments, reason = "the data of one template")]
fn change_page(
    shell: Shell,
    target: &CodeTarget,
    links: &ChangeLinks,
    mode: &'static str,
    blob: String,
    new_path: String,
    commit: CommitForm,
    errors: Vec<String>,
) -> ChangePage {
    let deleting = mode == "delete";
    ChangePage {
        shell,
        repo: target.header.clone(),
        heading: i18n::tf(
            if deleting {
                "file_edit.delete_heading"
            } else {
                "file_edit.rename_heading"
            },
            "path",
            &target.path,
        ),
        intro: i18n::tf(
            if deleting {
                "file_edit.delete_text"
            } else {
                "file_edit.rename_text"
            },
            "path",
            &target.path,
        ),
        mode,
        action: if deleting {
            links.delete(&target.path)
        } else {
            links.rename(&target.path)
        },
        cancel_url: target.src_url(&target.path),
        new_path,
        blob,
        submit_label: i18n::t(if deleting {
            "file_edit.delete_submit"
        } else {
            "file_edit.rename_submit"
        })
        .into_owned(),
        commit,
        errors,
    }
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    change_get(ctx, user, owner, name, rest, uri, "delete").await
}

async fn rename_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    change_get(ctx, user, owner, name, rest, uri, "rename").await
}

async fn change_get(
    ctx: Ctx,
    user: SignedInUser,
    owner: String,
    name: String,
    rest: String,
    uri: axum::http::Uri,
    mode: &'static str,
) -> Response {
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let stat = match stat_file(&ctx, &user, &target, &uri).await {
        Ok(stat) => stat,
        Err(response) => return response,
    };
    let shell = shell(&ctx, &user, &uri).await;
    let message = default_change_message(mode, &target.path, &target.path);
    let commit = CommitForm::fresh(&target, &shell_name(&shell), message);
    render(&change_page(
        shell,
        &target,
        &links,
        mode,
        stat.id,
        target.path.clone(),
        commit,
        Vec::new(),
    ))
}

fn default_change_message(mode: &str, from: &str, to: &str) -> String {
    if mode == "delete" {
        format!("Delete {}", file_name(from))
    } else {
        format!("Rename {from} to {to}")
    }
}

async fn delete_submit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Response {
    change_post(ctx, user, owner, name, rest, uri, body, "delete").await
}

async fn rename_submit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Response {
    change_post(ctx, user, owner, name, rest, uri, body, "rename").await
}

#[allow(clippy::too_many_arguments, reason = "the parts of one request")]
async fn change_post(
    ctx: Ctx,
    user: SignedInUser,
    owner: String,
    name: String,
    rest: String,
    uri: axum::http::Uri,
    body: Bytes,
    mode: &'static str,
) -> Response {
    if body.len() > MAX_FORM_BYTES {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Some(posted) = Posted::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let blob = posted.get("blob").to_owned();
    let new_path = typed_path(posted.get("new_path"));
    let form = posted.commit_form(&target, &default_change_message(mode, &target.path, &new_path));
    let op = if mode == "delete" {
        FileOp::Delete {
            path: target.path.clone(),
            expect: ExpectedFile::Blob(blob.clone()),
        }
    } else {
        FileOp::Move {
            from: target.path.clone(),
            to: new_path.clone(),
            content: None,
            mode: None,
            expect: ExpectedFile::Blob(blob.clone()),
        }
    };
    match commit(&ctx, &user, &target, &form, vec![op]).await {
        Ok(done) => {
            let next = if mode == "delete" {
                parent(&target.path).to_owned()
            } else {
                new_path
            };
            redirect_to(&target, &done, &next)
        }
        Err(errors) => {
            let shell = shell(&ctx, &user, &uri).await;
            failed(render(&change_page(
                shell, &target, &links, mode, blob, new_path, form, errors,
            )))
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Upload

#[derive(Template)]
#[template(path = "pages/code/upload.html")]
struct UploadPage {
    shell: Shell,
    repo: RepoHeader,
    action: String,
    cancel_url: String,
    /// The directory the files go into; empty for the root.
    directory: String,
    commit: CommitForm,
    errors: Vec<String>,
}

fn upload_page_data(
    shell: Shell,
    target: &CodeTarget,
    links: &ChangeLinks,
    commit: CommitForm,
    errors: Vec<String>,
) -> UploadPage {
    // The CSRF token of a multipart form travels in the query string of its action.
    let query = serde_urlencoded::to_string([("_csrf", shell.csrf.as_str())]).unwrap_or_default();
    UploadPage {
        action: format!("{}?{query}", links.upload(&target.path)),
        cancel_url: target.src_url(&target.path),
        directory: target.path.clone(),
        repo: target.header.clone(),
        shell,
        commit,
        errors,
    }
}

async fn upload_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let shell = shell(&ctx, &user, &uri).await;
    let commit = CommitForm::fresh(&target, &shell_name(&shell), String::new());
    render(&upload_page_data(shell, &target, &links, commit, Vec::new()))
}

async fn upload_submit(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, rest)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
    mut multipart: Multipart,
) -> Response {
    let uri = request_uri(&uri);
    let target = match prepare(&ctx, &user, &owner, &name, &rest, &uri).await {
        Ok(target) => target,
        Err(response) => return response,
    };
    let Some(links) = ChangeLinks::of(&target) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut read_failed = false;
    loop {
        match multipart.next_field().await {
            Ok(Some(field)) => {
                let field_name = field.name().unwrap_or_default().to_owned();
                if field_name == "files" {
                    let file_name = field.file_name().unwrap_or_default().to_owned();
                    match field.bytes().await {
                        // An empty file input sends an empty part without a name.
                        Ok(bytes) if !file_name.is_empty() => files.push((file_name, bytes.to_vec())),
                        Ok(_) => {}
                        Err(_) => {
                            read_failed = true;
                            break;
                        }
                    }
                } else {
                    match field.text().await {
                        Ok(text) => fields.push((field_name, text)),
                        Err(_) => {
                            read_failed = true;
                            break;
                        }
                    }
                }
            }
            Ok(None) => break,
            Err(_) => {
                read_failed = true;
                break;
            }
        }
    }
    let posted = Posted(fields);
    let default_message = match files.as_slice() {
        [(only, _)] => format!("Upload {}", base_name(only)),
        many => format!("Upload {} files", many.len()),
    };
    let form = posted.commit_form(&target, &default_message);
    let result = if read_failed {
        Err(vec![i18n::error_text(
            i18n::current(),
            cove_core::codes::TOO_LONG,
        )])
    } else if files.is_empty() {
        Err(vec![i18n::t("file_edit.no_files").into_owned()])
    } else {
        let ops = files
            .into_iter()
            .map(|(name, bytes)| FileOp::Write {
                path: join(&target.path, base_name(&name)),
                content: FileData::Bytes(bytes),
                mode: None,
                expect: ExpectedFile::Any,
            })
            .collect();
        commit(&ctx, &user, &target, &form, ops).await
    };
    match result {
        Ok(done) => redirect_to(&target, &done, &target.path),
        Err(errors) => {
            let shell = shell(&ctx, &user, &uri).await;
            failed(render(&upload_page_data(shell, &target, &links, form, errors)))
        }
    }
}

/// The name of an uploaded file without any directory a client may have put in front of it.
fn base_name(name: &str) -> &str {
    name.rsplit(['/', '\\']).next().unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_cleaned_and_split() {
        assert_eq!(typed_path(" /a/b.txt/ "), "a/b.txt");
        assert_eq!(parent("a/b/c.txt"), "a/b");
        assert_eq!(parent("c.txt"), "");
        assert_eq!(join("", "x"), "x");
        assert_eq!(join("d", "x"), "d/x");
        assert_eq!(base_name("C:\\dir\\f.png"), "f.png");
        assert_eq!(base_name("../../f.png"), "f.png");
    }

    #[test]
    fn languages_follow_the_extension() {
        assert_eq!(language_of("docs/README.md"), "markdown");
        assert_eq!(language_of("a/b.RS"), "rust");
        assert_eq!(language_of("Makefile"), "");
    }
}
