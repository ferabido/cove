//! Issue and pull request templates (E10.14), read from the default branch of the repository.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`list_issue_templates`] | the templates, the settings of `config.yml` and the files that failed to parse | whoever may read the issues |
//! | [`get_issue_template`] | one template by its file path | whoever may read the issues |
//! | [`list_pull_request_templates`] | the pull request templates | whoever may read the pull requests |
//! | [`prepare_template_issue`] | the title, body, labels and assignees an issue opened from a template gets | whoever may read the issues |
//!
//! Ported from Gitea (MIT), modules/issue/template/template.go, routers/web/repo/issue_template.go and
//! the documentation "Issue and Pull Request templates", see THIRD-PARTY-NOTICES.md. The same places as
//! Gitea (and GitHub) are searched:
//!
//! - **Issue template directories** (`.gitea`, `.github`, `.gitlab` and the root; `ISSUE_TEMPLATE` or
//!   `issue_template`): every `*.md` (front matter `name`, `about`, `title`, `labels`, `assignees`, `ref`)
//!   and `*.yaml`/`*.yml` (an issue form, see [`FormField`]) is a template; `config.yaml`/`config.yml` is
//!   the configuration ([`TemplateConfig`]: `blank_issues_enabled`, `contact_links`).
//! - **Single files** (`ISSUE_TEMPLATE.md`, `.yaml`, `.yml`, in any case of the name, in the root, `.gitea`,
//!   `.github`, `.gitlab`): one template; a Markdown file without front matter is accepted (its name is
//!   the file name).
//! - **Pull request templates**: `PULL_REQUEST_TEMPLATE.md`, `.yaml`, `.yml` (any case) in the root,
//!   `.gitea`, `.github`, `.gitlab` and `docs`, and the directories `PULL_REQUEST_TEMPLATE` /
//!   `pull_request_template` of the same places.
//!
//! A template that does not parse is not listed; [`TemplateIssue`] names its file and the problem
//! (code and path, no text) so a page or tool can say what to fix. Files over 64 KiB and more than
//! [`DIR_ENTRIES`] files of one directory are not read. A repository without commits has no templates.
//!
//! What the repository's own `ref` of a template means (the branch an issue refers to) is not stored:
//! issues have no ref yet, the value is only reported.

use serde::Serialize;

use super::TITLE_MAX_LEN;
use super::template_form::{self, FormAnswers};
use super::template_parse::{self, ParsedConfig};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, FieldError, codes};
use crate::repos::access::{self, Db, Wanted};
use crate::repos::{RepoRef, Unit};

/// The most bytes of one template file that are read.
pub const FILE_BYTES: u64 = 64 * 1024;
/// The most files read from one template directory.
pub const DIR_ENTRIES: usize = 50;
/// Time for the git reads.
const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The directories of issue templates, in the order of precedence (Gitea's `IssueTemplateDirCandidates`).
const ISSUE_DIRS: [&str; 8] = [
    "ISSUE_TEMPLATE",
    "issue_template",
    ".gitea/ISSUE_TEMPLATE",
    ".gitea/issue_template",
    ".github/ISSUE_TEMPLATE",
    ".github/issue_template",
    ".gitlab/ISSUE_TEMPLATE",
    ".gitlab/issue_template",
];
/// The directories where a single issue template file may be, root first.
const ISSUE_FILE_DIRS: [&str; 4] = ["", ".gitea/", ".github/", ".gitlab/"];
/// The places of pull request templates.
const PR_PLACES: [&str; 5] = ["", ".gitea/", ".github/", ".gitlab/", "docs/"];
const EXTENSIONS: [&str; 3] = ["md", "yaml", "yml"];

/// Whether a template is Markdown or a form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateKind {
    /// A Markdown file: its text is the start of the body.
    Markdown,
    /// A YAML issue form: fields that are turned into the body.
    Form,
}

/// The kind of a field of an issue form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    /// Text shown in the form only.
    Markdown,
    /// A multi-line text.
    Textarea,
    /// A one-line text.
    Input,
    /// A choice among options.
    Dropdown,
    /// A list of options that can be ticked.
    Checkboxes,
}

/// An option of a dropdown or of checkboxes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FormOption {
    /// The text.
    pub label: String,
    /// Checkboxes only: has to be ticked.
    pub required: bool,
}

/// A field of an issue form (Gitea's `IssueFormField`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FormField {
    /// The kind.
    pub kind: FieldKind,
    /// The `id` of the form; `None` when it has none.
    pub id: Option<String>,
    /// How the answer is addressed: the `id`, or the position of the field in the body (`0`, `1`, ...).
    pub key: String,
    /// The name of the form control, `form-field-<key>` (checkboxes: `form-field-<key>-<option>`).
    pub control: String,
    /// The label (the heading of the answer in the body).
    pub label: String,
    /// The description shown under the label.
    pub description: String,
    /// The placeholder of an input or textarea.
    pub placeholder: String,
    /// Markdown: the text; input and textarea: the default value.
    pub value: String,
    /// Textarea: the language of the code fence the answer is put in; empty: plain text.
    pub render: String,
    /// Dropdown and checkboxes: the options.
    pub options: Vec<FormOption>,
    /// Dropdown: several may be chosen.
    pub multiple: bool,
    /// Dropdown: the option (position, from 0) chosen first.
    pub default: Option<usize>,
    /// The answer is required (checkboxes: see the options).
    pub required: bool,
    /// Input: the answer has to be a number.
    pub is_number: bool,
    /// Shown in the form.
    pub in_form: bool,
    /// Written into the body.
    pub in_content: bool,
}

/// An issue or pull request template.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IssueTemplate {
    /// The path of the file in the repository.
    pub file: String,
    /// Markdown or form.
    pub kind: TemplateKind,
    /// The name shown in the chooser (the file name when a single file has none).
    pub name: String,
    /// What it is for.
    pub about: String,
    /// The title an issue opened from it starts with.
    pub title: String,
    /// The labels it sets, by name.
    pub labels: Vec<String>,
    /// The users it assigns, by name.
    pub assignees: Vec<String>,
    /// The ref (branch or tag) the issue refers to, as written.
    pub git_ref: Option<String>,
    /// Markdown: the text after the front matter; form: empty.
    pub content: String,
    /// Form: the fields, in order; Markdown: none.
    pub fields: Vec<FormField>,
}

/// A link of `config.yml` to somewhere else (shown next to the templates).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ContactLink {
    /// The name.
    pub name: String,
    /// The address; `http` or `https`.
    pub url: String,
    /// What it is for.
    pub about: String,
}

/// The settings of `config.yml` next to the issue templates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateConfig {
    /// Whether an issue may be opened without a template (default: yes).
    pub blank_issues_enabled: bool,
    /// Links to other places for questions and support.
    pub contact_links: Vec<ContactLink>,
}

impl Default for TemplateConfig {
    fn default() -> Self {
        Self {
            blank_issues_enabled: true,
            contact_links: Vec::new(),
        }
    }
}

/// A file that is no valid template or configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TemplateProblem {
    /// The file.
    pub file: String,
    /// What is wrong, one of [`codes`] (`required`, `invalid`, `unknown`, `too_long`, `already_exists`).
    pub code: &'static str,
    /// Where: the path inside the file (`body[2].attributes.label`, `labels`, `contact_links[0].url`).
    pub path: String,
}

/// What [`list_issue_templates`] found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IssueTemplates {
    /// The default branch the files were read from; `None` when `HEAD` is detached.
    pub branch: Option<String>,
    /// The valid templates: the directories in order, then the single files.
    pub templates: Vec<IssueTemplate>,
    /// The files that did not parse.
    pub problems: Vec<TemplateProblem>,
    /// The settings; the defaults when there is no valid `config.yml`.
    pub config: TemplateConfig,
}

/// What [`prepare_template_issue`] makes of a template and the answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateIssue {
    /// The title: the one given, else the template's.
    pub title: String,
    /// The body: the form's answers, or the template text (or the one given).
    pub body: String,
    /// The labels of the template.
    pub labels: Vec<String>,
    /// The assignees of the template.
    pub assignees: Vec<String>,
}

fn lower(text: &str) -> String {
    text.to_ascii_lowercase()
}

/// `true` for the file names of configuration (`config.yml`, `config.yaml`).
fn is_config(name: &str) -> bool {
    matches!(name, "config.yml" | "config.yaml")
}

/// The extension of a template file (`md`, `yaml`, `yml`), case-insensitively.
fn extension(name: &str) -> Option<&'static str> {
    let (_, ext) = name.rsplit_once('.')?;
    let ext = lower(ext);
    EXTENSIONS.into_iter().find(|candidate| *candidate == ext)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The single-file candidates: `<dir><stem>.<ext>` for the stems in both cases.
fn single_files(places: &[&str], stem: &str) -> Vec<String> {
    let mut paths = Vec::new();
    for place in places {
        for stem in [stem.to_owned(), lower(stem)] {
            for ext in EXTENSIONS {
                paths.push(format!("{place}{stem}.{ext}"));
            }
        }
    }
    paths
}

async fn read(
    ctx: &Ctx,
    repo: cove_store::ids::RepoId,
    files: Vec<String>,
    dirs: Vec<String>,
) -> Result<cove_git::DefaultBranchFiles, Error> {
    ctx.repos()
        .read_default_branch_files(
            repo.get(),
            cove_git::ReadFiles {
                files,
                dirs,
                max_file_bytes: FILE_BYTES,
                max_dir_entries: DIR_ENTRIES,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|error| {
            if matches!(error, cove_git::GitError::DeadlineExceeded) {
                return Error::DeadlineExceeded;
            }
            tracing::error!(repo = %repo, error = %error, "cannot read the templates of a repository");
            Error::Internal
        })
}

/// Reads the issue templates of a repository from its default branch: the directories in order, then the
/// single files, and the settings of the first valid `config.yml`.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository and the issues unit);
/// `DeadlineExceeded`.
pub async fn list_issue_templates(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<IssueTemplates, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Issues))
        .await?;
    let files = single_files(&ISSUE_FILE_DIRS, "ISSUE_TEMPLATE");
    let dirs = ISSUE_DIRS.iter().map(|dir| (*dir).to_owned()).collect();
    let read = read(ctx, granted.row().id, files.clone(), dirs).await?;
    let mut found = IssueTemplates {
        branch: read.branch,
        templates: Vec::new(),
        problems: Vec::new(),
        config: TemplateConfig::default(),
    };
    let mut config_done = false;
    // Directories first (the files come in the order of the directories asked), then the single files.
    let (singles, in_dirs): (Vec<_>, Vec<_>) = read.files.into_iter().partition(|f| files.contains(&f.path));
    for file in in_dirs {
        let name = file_name(&file.path);
        if is_config(name) {
            if config_done {
                continue;
            }
            match template_parse::parse_config(&file.data) {
                Ok(ParsedConfig(config)) => {
                    found.config = config;
                    config_done = true;
                }
                Err(problem) => found.problems.push(problem.in_file(&file.path)),
            }
        } else if extension(name).is_some() {
            match template_parse::parse_template(&file.path, &file.data, false) {
                Ok(template) => found.templates.push(template),
                Err(problem) => found.problems.push(problem.in_file(&file.path)),
            }
        }
    }
    for file in singles {
        match template_parse::parse_template(&file.path, &file.data, true) {
            Ok(template) => found.templates.push(template),
            Err(problem) => found.problems.push(problem.in_file(&file.path)),
        }
    }
    Ok(found)
}

/// One issue template of a repository by the path of its file (as listed by [`list_issue_templates`]).
///
/// Errors: as [`list_issue_templates`]; `NotFound` when there is no valid template with this path.
pub async fn get_issue_template(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    file: &str,
) -> Result<IssueTemplate, Error> {
    list_issue_templates(ctx, actor, repo)
        .await?
        .templates
        .into_iter()
        .find(|template| template.file == file)
        .ok_or(Error::NotFound)
}

/// The pull request templates of a repository, read from its default branch: single files in the order
/// root, `.gitea`, `.github`, `.gitlab`, `docs`, then the directories `PULL_REQUEST_TEMPLATE` of the same
/// places. Whoever may read the pull requests.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `DeadlineExceeded`.
pub async fn list_pull_request_templates(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
) -> Result<(Vec<IssueTemplate>, Vec<TemplateProblem>), Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::PullRequests))
        .await?;
    let files = single_files(&PR_PLACES, "PULL_REQUEST_TEMPLATE");
    let dirs: Vec<String> = PR_PLACES
        .iter()
        .flat_map(|place| {
            ["PULL_REQUEST_TEMPLATE", "pull_request_template"].map(|dir| format!("{place}{dir}"))
        })
        .collect();
    let read = read(ctx, granted.row().id, files.clone(), dirs).await?;
    let (singles, in_dirs): (Vec<_>, Vec<_>) = read.files.into_iter().partition(|f| files.contains(&f.path));
    let mut templates = Vec::new();
    let mut problems = Vec::new();
    for (file, lenient) in singles
        .into_iter()
        .map(|f| (f, true))
        .chain(in_dirs.into_iter().map(|f| (f, false)))
    {
        if extension(file_name(&file.path)).is_none() {
            continue;
        }
        match template_parse::parse_template(&file.path, &file.data, lenient) {
            Ok(template) => templates.push(template),
            Err(problem) => problems.push(problem.in_file(&file.path)),
        }
    }
    Ok((templates, problems))
}

/// Makes what an issue opened from `template` gets: the title (`title` when not blank, else the
/// template's), the body (a form: the answers written as Markdown, see [`FormAnswers`]; Markdown: `body`
/// when given, else the template's text), the labels and the assignees. The caller opens the issue with
/// [`create_issue`](super::create_issue) and sets labels and assignees where the actor may.
///
/// Errors: as [`get_issue_template`]; `Invalid` with the fields of the form that are wrong (`required`,
/// `invalid`), named by their `key` as `answers.<key>`.
pub async fn prepare_template_issue(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    file: &str,
    title: Option<&str>,
    body: Option<&str>,
    answers: &FormAnswers,
) -> Result<TemplateIssue, Error> {
    let template = get_issue_template(ctx, actor, repo, file).await?;
    render_template_issue(&template, title, body, answers)
}

/// [`prepare_template_issue`] for a template already read.
pub fn render_template_issue(
    template: &IssueTemplate,
    title: Option<&str>,
    body: Option<&str>,
    answers: &FormAnswers,
) -> Result<TemplateIssue, Error> {
    let title = title
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map_or_else(|| template.title.clone(), str::to_owned);
    let body = match template.kind {
        TemplateKind::Form => {
            template_form::render(template, answers).map_err(|fields| Error::Invalid { fields })?
        }
        TemplateKind::Markdown => body.map_or_else(|| template.content.clone(), str::to_owned),
    };
    if title.chars().count() > TITLE_MAX_LEN {
        return Err(Error::Invalid {
            fields: vec![FieldError::new("title", codes::TOO_LONG)],
        });
    }
    Ok(TemplateIssue {
        title,
        body,
        labels: template.labels.clone(),
        assignees: template.assignees.clone(),
    })
}
