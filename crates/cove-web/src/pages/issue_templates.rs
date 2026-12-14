//! Issue templates on the pages (E10.14): the chooser `/{owner}/{repo}/issues/new/choose` (the templates of
//! the default branch, a blank issue where `config.yml` allows it, its contact links), and the new issue
//! page opened from a template (`/issues/new?template=<file>`): a Markdown template pre-fills the title,
//! the body, the labels and the assignees of the ordinary form (see `issues.rs`); a YAML issue form has a
//! page of its own with a control for every field, whose answers `cove_core::issues` turns into the body.
//!
//! Which templates exist and what a valid one is, is decided by the services; the page shows them.

use askama::Template;
use axum::Router;
use axum::extract::{OriginalUri, Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use cove_auth_web::SignedInUser;
use cove_core::issues::{
    self, AssigneeChange, CreateIssue, FieldKind, FormAnswers, IssueRef, IssueTemplate, LabelRef,
    TemplateKind,
};
use cove_core::users::UserRef;
use cove_core::{Ctx, Error};

use super::markup;
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n::{self, Locale};
use crate::render;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new().route("/{owner}/{repo}/issues/new/choose", get(choose))
}

/// Percent-encodes a value of a query string.
fn urlencode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

struct TemplateLink {
    name: String,
    about: String,
    url: String,
    form: bool,
}

struct Contact {
    name: String,
    about: String,
    url: String,
}

#[derive(Template)]
#[template(path = "pages/issues/choose.html")]
struct ChoosePage {
    shell: Shell,
    repo: RepoHeader,
    templates: Vec<TemplateLink>,
    blank_url: Option<String>,
    contacts: Vec<Contact>,
}

async fn choose(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name)): Path<(String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let found = match issues::list_issue_templates(&ctx, user.actor(), header.repo_ref()).await {
        Ok(found) => found,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let new_path = header.path("/issues/new");
    // Nothing to choose from: the plain form (Gitea does the same).
    if found.templates.is_empty() && found.config.contact_links.is_empty() {
        return Redirect::to(&new_path).into_response();
    }
    let templates = found
        .templates
        .iter()
        .map(|template| TemplateLink {
            name: template.name.clone(),
            about: template.about.clone(),
            url: format!("{new_path}?template={}", urlencode(&template.file)),
            form: template.kind == TemplateKind::Form,
        })
        .collect();
    let blank_allowed = found.config.blank_issues_enabled || found.templates.is_empty();
    render(&ChoosePage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        repo: header,
        templates,
        blank_url: blank_allowed.then_some(new_path),
        contacts: found
            .config
            .contact_links
            .into_iter()
            .map(|link| Contact {
                name: link.name,
                about: link.about,
                url: link.url,
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------------------------------
// The new issue page from a template

/// What `issues.rs` does with `?template=`.
pub(crate) enum Opened {
    /// No template (or none that exists): the ordinary blank form.
    Blank,
    /// A Markdown template: the ordinary form, pre-filled.
    Prefill(Prefill),
    /// A form: this page.
    Page(Response),
}

/// The pre-filled ordinary form.
pub(crate) struct Prefill {
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) labels: Vec<String>,
    pub(crate) assignees: String,
}

struct OptionRow {
    label: String,
    value: String,
    control: String,
    selected: bool,
    required: bool,
}

struct FieldRow {
    kind: &'static str,
    control: String,
    label: String,
    description_html: String,
    html: String,
    value: String,
    placeholder: String,
    required: bool,
    is_number: bool,
    multiple: bool,
    options: Vec<OptionRow>,
    error: Option<String>,
}

#[derive(Template)]
#[template(path = "pages/issues/new_form.html")]
struct FormPage {
    shell: Shell,
    repo: RepoHeader,
    action: String,
    cancel_url: String,
    template_file: String,
    template_name: String,
    about_html: String,
    title: String,
    title_error: Option<String>,
    general_error: Option<String>,
    fields: Vec<FieldRow>,
}

fn query_value(raw: Option<&str>, key: &str) -> Option<String> {
    let pairs: Vec<(String, String)> = raw.and_then(|raw| serde_urlencoded::from_str(raw).ok())?;
    pairs.into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// The rows of the form: the answers given (`controls`) or the defaults, and the errors by field key.
fn rows(
    template: &IssueTemplate,
    controls: Option<&[(String, String)]>,
    errors: &[(String, String)],
) -> Vec<FieldRow> {
    let posted = |name: &str| -> Vec<&str> {
        controls
            .unwrap_or_default()
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    };
    template
        .fields
        .iter()
        .filter(|field| field.in_form)
        .map(|field| {
            let kind = match field.kind {
                FieldKind::Markdown => "markdown",
                FieldKind::Textarea => "textarea",
                FieldKind::Input => "input",
                FieldKind::Dropdown => "dropdown",
                FieldKind::Checkboxes => "checkboxes",
            };
            let value = match (field.kind, controls) {
                (FieldKind::Input | FieldKind::Textarea, Some(_)) => {
                    posted(&field.control).first().copied().unwrap_or("").to_owned()
                }
                _ => field.value.clone(),
            };
            let options = field
                .options
                .iter()
                .enumerate()
                .map(|(position, option)| {
                    let control = match field.kind {
                        FieldKind::Checkboxes => format!("{}-{position}", field.control),
                        _ => field.control.clone(),
                    };
                    let selected = match (field.kind, controls) {
                        (FieldKind::Checkboxes, Some(_)) => posted(&control).contains(&"on"),
                        (FieldKind::Checkboxes, None) => false,
                        (_, Some(_)) => posted(&field.control).contains(&position.to_string().as_str()),
                        // The first option is what a browser chooses when nothing is.
                        (_, None) => field.default.unwrap_or(0) == position && !field.multiple,
                    };
                    OptionRow {
                        label: option.label.clone(),
                        value: position.to_string(),
                        control,
                        selected,
                        required: option.required,
                    }
                })
                .collect();
            FieldRow {
                kind,
                control: field.control.clone(),
                label: field.label.clone(),
                description_html: if field.description.is_empty() {
                    String::new()
                } else {
                    markup::render(None, &field.description).html().to_owned()
                },
                html: if field.kind == FieldKind::Markdown {
                    markup::render(None, &field.value).html().to_owned()
                } else {
                    String::new()
                },
                value,
                placeholder: field.placeholder.clone(),
                required: field.required,
                is_number: field.is_number,
                multiple: field.multiple,
                options,
                error: errors
                    .iter()
                    .find(|(key, _)| *key == field.key)
                    .map(|(_, text)| text.clone()),
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn form_page(
    ctx: &Ctx,
    user: &SignedInUser,
    header: RepoHeader,
    path: &str,
    template: &IssueTemplate,
    title: String,
    controls: Option<&[(String, String)]>,
    errors: &[(String, String)],
    title_error: Option<String>,
    general_error: Option<String>,
) -> Response {
    let failed = !errors.is_empty() || title_error.is_some() || general_error.is_some();
    let fields = rows(template, controls, errors);
    let mut response = render(&FormPage {
        shell: Shell::new(ctx, user.viewer(), path, "").await,
        action: header.path("/issues/new"),
        cancel_url: header.path("/issues/new/choose"),
        template_file: template.file.clone(),
        template_name: template.name.clone(),
        about_html: markup::render(None, &template.about).html().to_owned(),
        repo: header,
        title,
        title_error,
        general_error,
        fields,
    });
    if failed {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

/// `GET /issues/new?template=<file>`: what the new issue page does with the template.
pub(crate) async fn open(
    ctx: &Ctx,
    user: &SignedInUser,
    header: &RepoHeader,
    path: &str,
    raw_query: Option<&str>,
) -> Opened {
    let Some(file) = query_value(raw_query, "template").filter(|file| !file.is_empty()) else {
        return Opened::Blank;
    };
    let template = match issues::get_issue_template(ctx, user.actor(), header.repo_ref(), &file).await {
        Ok(template) => template,
        // A template that is gone (or invalid) leaves the blank form.
        Err(Error::NotFound) => return Opened::Blank,
        Err(error) => return Opened::Page(repo_header::failure(&error, path)),
    };
    match template.kind {
        TemplateKind::Markdown => Opened::Prefill(Prefill {
            title: template.title,
            body: template.content,
            labels: template.labels,
            assignees: template.assignees.join(", "),
        }),
        TemplateKind::Form => {
            let title = template.title.clone();
            Opened::Page(
                form_page(
                    ctx,
                    user,
                    header.clone(),
                    path,
                    &template,
                    title,
                    None,
                    &[],
                    None,
                    None,
                )
                .await,
            )
        }
    }
}

/// `POST /issues/new` with a `template` that is a form: opens the issue from the answers. `None` for
/// anything else (no template, or a Markdown template, which the ordinary form handles).
pub(crate) async fn submit(
    ctx: &Ctx,
    user: &SignedInUser,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    body: &[u8],
) -> Option<Response> {
    let pairs: Vec<(String, String)> = serde_urlencoded::from_bytes(body).ok()?;
    let file = pairs
        .iter()
        .find(|(k, _)| k == "template")
        .map(|(_, v)| v.clone())?;
    let path = format!("/{owner}/{name}/issues/new");
    let header = match repo_header::load(ctx, user.viewer(), owner, name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return Some(response),
    };
    let template = match issues::get_issue_template(ctx, user.actor(), header.repo_ref(), &file).await {
        Ok(template) if template.kind == TemplateKind::Form => template,
        Ok(_) | Err(Error::NotFound) => return None,
        Err(error) => return Some(repo_header::failure(&error, &path)),
    };
    let locale = Locale::for_request(headers);
    let title = pairs
        .iter()
        .find(|(k, _)| k == "title")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let answers = FormAnswers::from_controls(&template, &pairs);
    let made = match issues::render_template_issue(&template, Some(&title), None, &answers) {
        Ok(made) => made,
        Err(Error::Invalid { fields }) => {
            let errors: Vec<(String, String)> = fields
                .iter()
                .map(|f| {
                    let key = f.field.strip_prefix("answers.").unwrap_or(&f.field).to_owned();
                    (key, i18n::error_text(locale, f.code))
                })
                .collect();
            let title_error = fields
                .iter()
                .find(|f| f.field == "title")
                .map(|f| i18n::error_text(locale, f.code));
            return Some(
                form_page(
                    ctx,
                    user,
                    header,
                    &path,
                    &template,
                    title,
                    Some(&pairs),
                    &errors,
                    title_error,
                    None,
                )
                .await,
            );
        }
        Err(error) => return Some(repo_header::failure(&error, &path)),
    };
    let created = issues::create_issue(
        ctx,
        user.actor(),
        CreateIssue {
            repo: header.repo_ref(),
            title: made.title.clone(),
            body: made.body,
        },
    )
    .await;
    match created {
        Ok(issue) => {
            let reference = IssueRef::new(header.repo_ref(), issue.number);
            // The template's labels and assignees, where the viewer may set them.
            if header.can_write {
                for label in made.labels {
                    let result =
                        issues::add_issue_label(ctx, user.actor(), reference.clone(), LabelRef::Name(label))
                            .await;
                    if let Err(error) = result {
                        tracing::warn!(%error, "a label of a template could not be set");
                    }
                }
                for assignee in made.assignees {
                    let change = AssigneeChange {
                        issue: reference.clone(),
                        user: UserRef::Name(assignee),
                    };
                    if let Err(error) = issues::add_assignee(ctx, user.actor(), change).await {
                        tracing::warn!(%error, "an assignee of a template could not be set");
                    }
                }
            }
            Some(Redirect::to(&format!("/{owner}/{name}/issues/{}", issue.number)).into_response())
        }
        Err(Error::Invalid { fields }) => {
            let title_error = fields
                .iter()
                .find(|f| f.field == "title")
                .map(|f| i18n::error_text(locale, f.code));
            let general = fields
                .iter()
                .find(|f| f.field != "title")
                .map(|f| i18n::error_text(locale, f.code));
            Some(
                form_page(
                    ctx,
                    user,
                    header,
                    &path,
                    &template,
                    title,
                    Some(&pairs),
                    &[],
                    title_error,
                    general,
                )
                .await,
            )
        }
        Err(Error::NotFound) => Some(StatusCode::NOT_FOUND.into_response()),
        Err(Error::Forbidden) => Some(StatusCode::FORBIDDEN.into_response()),
        Err(other) => {
            let text = i18n::error_message(locale, &other);
            Some(
                form_page(
                    ctx,
                    user,
                    header,
                    &path,
                    &template,
                    title,
                    Some(&pairs),
                    &[],
                    None,
                    Some(text),
                )
                .await,
            )
        }
    }
}
