//! Issue and pull request templates (E10.14), in the `issues` toolset: read the templates of a repository
//! (Markdown with front matter, YAML issue forms, `config.yml`) and open an issue from one. The rules (where
//! templates are searched, what a valid one is, how answers become the body) are in `cove_core::issues`.
//! Texts written in the repository's files are user content: [`Untrusted`]. File paths, label names and user
//! names stay plain strings because they are passed back as arguments.

use std::collections::BTreeMap;

use cove_core::issues::{
    self, Answer, AssigneeChange, CreateIssue, FieldKind, FormAnswers, FormField, IssueRef, IssueTemplate,
    LabelRef, TemplateKind, TemplateProblem,
};
use cove_core::repos::RepoRef;
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];
/// The repository scope reads the pull request templates (the pull requests unit has no category of its own).
const REPOSITORY_READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];

/// The most bytes of a template's text in a result.
const CONTENT_BYTES: usize = 6_000;
/// The most bytes of a pull request template's text in a list.
const LIST_CONTENT_BYTES: usize = 2_000;
/// The most bytes of the texts of a form field.
const FIELD_BYTES: usize = 1_000;

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "issues",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    LIST_ISSUE_TEMPLATES,
    "list_issue_templates",
    "List issue templates",
    "List the issue templates of a repository, read from its default branch (.gitea, .github, .gitlab or the root: ISSUE_TEMPLATE directories and single files, Markdown and YAML forms), with the settings of config.yml (blank issues allowed, contact links) and the files that failed to parse. Use get_issue_template for the fields of one.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    GET_ISSUE_TEMPLATE,
    "get_issue_template",
    "Get an issue template",
    "Get one issue template by the file path from list_issue_templates: for a Markdown template its text, title, labels and assignees; for a form its typed fields (kind, key, label, options, required). Fill a form with create_issue_from_template, giving answers by field key.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    LIST_PULL_REQUEST_TEMPLATES,
    "list_pull_request_templates",
    "List pull request templates",
    "List the pull request templates of a repository, read from its default branch (PULL_REQUEST_TEMPLATE files in the root, .gitea, .github, .gitlab or docs, and PULL_REQUEST_TEMPLATE directories), with their text cut when long.",
    Effect::Read,
    REPOSITORY_READ_SCOPES
);
spec!(
    CREATE_ISSUE_FROM_TEMPLATE,
    "create_issue_from_template",
    "Create an issue from a template",
    "Open an issue from an issue template. A form template turns answers (by field key: text, or a list of option labels or positions) into the body, checking required fields; a Markdown template uses its text, or body when given. The title defaults to the template's. The template's labels and assignees are set where you may. Returns the issue's number.",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_ISSUE_TEMPLATES, list_issue_templates)
        .add(GET_ISSUE_TEMPLATE, get_issue_template)
        .add(LIST_PULL_REQUEST_TEMPLATES, list_pull_request_templates)
        .add(CREATE_ISSUE_FROM_TEMPLATE, create_issue_from_template);
}

// ---------------------------------------------------------------------------------------------------
// Output types

/// Markdown or form.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KindArg {
    Markdown,
    Form,
}

impl From<TemplateKind> for KindArg {
    fn from(kind: TemplateKind) -> KindArg {
        match kind {
            TemplateKind::Markdown => KindArg::Markdown,
            TemplateKind::Form => KindArg::Form,
        }
    }
}

/// The kind of a form field.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldKindArg {
    Markdown,
    Textarea,
    Input,
    Dropdown,
    Checkboxes,
}

impl From<FieldKind> for FieldKindArg {
    fn from(kind: FieldKind) -> FieldKindArg {
        match kind {
            FieldKind::Markdown => FieldKindArg::Markdown,
            FieldKind::Textarea => FieldKindArg::Textarea,
            FieldKind::Input => FieldKindArg::Input,
            FieldKind::Dropdown => FieldKindArg::Dropdown,
            FieldKind::Checkboxes => FieldKindArg::Checkboxes,
        }
    }
}

/// A template in a list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TemplateBrief {
    /// The path of the file in the repository (pass it to get_issue_template).
    pub file: String,
    /// `markdown` or `form`.
    pub kind: KindArg,
    /// The name (user content).
    pub name: Untrusted,
    /// What it is for (user content).
    pub about: Untrusted,
    /// The title an issue starts with (user content); absent when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Untrusted>,
    /// The labels it sets.
    pub labels: Vec<String>,
    /// The user names it assigns.
    pub assignees: Vec<String>,
    /// A pull request template's text (user content), cut when long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<Untrusted>,
}

impl TemplateBrief {
    fn of(template: &IssueTemplate, content_bytes: Option<usize>) -> TemplateBrief {
        TemplateBrief {
            file: template.file.clone(),
            kind: template.kind.into(),
            name: Untrusted::bounded(&template.name, FIELD_BYTES),
            about: Untrusted::bounded(&template.about, FIELD_BYTES),
            title: Untrusted::non_empty(&template.title),
            labels: template.labels.clone(),
            assignees: template.assignees.clone(),
            content: content_bytes
                .filter(|_| !template.content.is_empty())
                .map(|max| Untrusted::bounded(&template.content, max)),
        }
    }
}

/// A file that is no valid template.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TemplateProblemView {
    /// The file.
    pub file: String,
    /// What is wrong: `required`, `invalid`, `unknown`, `too_long`, `already_exists`, `out_of_range`,
    /// `not_allowed`.
    pub code: String,
    /// Where in the file (`body[2].attributes.label`); empty for the file as a whole.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
}

impl From<TemplateProblem> for TemplateProblemView {
    fn from(problem: TemplateProblem) -> TemplateProblemView {
        TemplateProblemView {
            file: problem.file,
            code: problem.code.to_owned(),
            path: problem.path,
        }
    }
}

/// A link of config.yml.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ContactLinkView {
    /// The name (user content).
    pub name: Untrusted,
    /// The web address (user content).
    pub url: Untrusted,
    /// What it is for (user content).
    pub about: Untrusted,
}

/// The result of `list_issue_templates`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueTemplateList {
    /// The default branch the files were read from; absent when HEAD is detached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whether an issue may be opened without a template (config.yml `blank_issues_enabled`).
    pub blank_issues_enabled: bool,
    /// Links to other places (config.yml `contact_links`).
    pub contact_links: Vec<ContactLinkView>,
    /// The valid templates: directories first, then single files.
    pub templates: Vec<TemplateBrief>,
    /// Files that did not parse.
    pub invalid: Vec<TemplateProblemView>,
}

impl ToolOutput for IssueTemplateList {}

/// An option of a dropdown or checkboxes field.
#[derive(Debug, Serialize, JsonSchema)]
pub struct OptionView {
    /// The text (user content); answers may name it or its position.
    pub label: Untrusted,
    /// Checkboxes: has to be ticked.
    pub required: bool,
}

/// A field of a form.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FieldView {
    /// `markdown` (text shown in the form only), `textarea`, `input`, `dropdown` or `checkboxes`.
    pub kind: FieldKindArg,
    /// The key to answer with: the field's id, or its position in the form when it has none.
    pub key: String,
    /// The label (user content).
    pub label: Untrusted,
    /// The description (user content); absent when empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Untrusted>,
    /// Markdown: the text; input and textarea: the default value (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Untrusted>,
    /// Dropdown and checkboxes: the options.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<OptionView>,
    /// Dropdown: several options may be chosen.
    pub multiple: bool,
    /// Dropdown: the position (from 0) chosen by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<usize>,
    /// An answer is required (checkboxes: see the options).
    pub required: bool,
    /// Input: the answer must be a number.
    pub is_number: bool,
    /// The answer is written into the issue body (markdown fields never are).
    pub in_body: bool,
}

impl FieldView {
    fn of(field: &FormField) -> FieldView {
        FieldView {
            kind: field.kind.into(),
            key: field.key.clone(),
            label: Untrusted::bounded(&field.label, FIELD_BYTES),
            description: Untrusted::non_empty(&field.description),
            value: Untrusted::non_empty(&field.value),
            options: field
                .options
                .iter()
                .map(|option| OptionView {
                    label: Untrusted::bounded(&option.label, FIELD_BYTES),
                    required: option.required,
                })
                .collect(),
            multiple: field.multiple,
            default: field.default,
            required: field.required,
            is_number: field.is_number,
            in_body: field.in_content,
        }
    }
}

/// The result of `get_issue_template`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueTemplateDetail {
    /// The template.
    #[serde(flatten)]
    pub template: TemplateBrief,
    /// The ref (branch or tag) the template names, as written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// A Markdown template's text (user content), cut when long.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<Untrusted>,
    /// A form's fields in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldView>,
}

impl ToolOutput for IssueTemplateDetail {}

/// The result of `list_pull_request_templates`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PullRequestTemplateList {
    /// The templates in order of precedence: single files first.
    pub templates: Vec<TemplateBrief>,
    /// Files that did not parse.
    pub invalid: Vec<TemplateProblemView>,
}

impl ToolOutput for PullRequestTemplateList {}

/// The result of `create_issue_from_template`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TemplateIssueCreated {
    /// The issue's number in the repository.
    pub number: i64,
    /// The issue's title (user content).
    pub title: Untrusted,
    /// The labels that were set.
    pub labels_set: Vec<String>,
    /// The assignees that were set.
    pub assignees_set: Vec<String>,
    /// Labels and assignees of the template that could not be set (missing, or you may not set them).
    pub skipped: Vec<String>,
}

impl ToolOutput for TemplateIssueCreated {}

// ---------------------------------------------------------------------------------------------------
// Input types

/// Input of `list_issue_templates` and `list_pull_request_templates`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTemplatesInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `get_issue_template`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetIssueTemplateInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The template's file path, as in list_issue_templates.
    pub file: String,
}

/// One answer: a text, or a list of option labels or positions.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum AnswerArg {
    /// Input and textarea: the text; dropdown and checkboxes: one option's label or position.
    Text(String),
    /// Dropdown and checkboxes: the labels (or positions from 0 as text) of the chosen options.
    Choices(Vec<String>),
}

/// Input of `create_issue_from_template`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateFromTemplateInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The template's file path, as in list_issue_templates.
    pub file: String,
    /// The title; the template's title when omitted. At least one of them must be given.
    #[serde(default)]
    pub title: Option<String>,
    /// A Markdown template: the body instead of the template's text. Not for forms.
    #[serde(default)]
    pub body: Option<String>,
    /// A form: the answers by field key (see get_issue_template). Fields left out are answered empty.
    #[serde(default)]
    pub answers: BTreeMap<String, AnswerArg>,
}

// ---------------------------------------------------------------------------------------------------
// Tools

async fn list_issue_templates(
    call: ToolCall,
    input: ListTemplatesInput,
) -> Result<IssueTemplateList, ToolError> {
    let found =
        issues::list_issue_templates(call.ctx(), call.actor(), RepoRef::from(input.repository)).await?;
    Ok(IssueTemplateList {
        branch: found.branch,
        blank_issues_enabled: found.config.blank_issues_enabled,
        contact_links: found
            .config
            .contact_links
            .iter()
            .map(|link| ContactLinkView {
                name: Untrusted::bounded(&link.name, FIELD_BYTES),
                url: Untrusted::bounded(&link.url, FIELD_BYTES),
                about: Untrusted::bounded(&link.about, FIELD_BYTES),
            })
            .collect(),
        templates: found
            .templates
            .iter()
            .map(|template| TemplateBrief::of(template, None))
            .collect(),
        invalid: found.problems.into_iter().map(Into::into).collect(),
    })
}

async fn get_issue_template(
    call: ToolCall,
    input: GetIssueTemplateInput,
) -> Result<IssueTemplateDetail, ToolError> {
    let template = issues::get_issue_template(
        call.ctx(),
        call.actor(),
        RepoRef::from(input.repository),
        &input.file,
    )
    .await?;
    Ok(IssueTemplateDetail {
        template: TemplateBrief::of(&template, None),
        git_ref: template.git_ref.clone(),
        text: Untrusted::non_empty(&template.content)
            .map(|_| Untrusted::bounded(&template.content, CONTENT_BYTES)),
        fields: template.fields.iter().map(FieldView::of).collect(),
    })
}

async fn list_pull_request_templates(
    call: ToolCall,
    input: ListTemplatesInput,
) -> Result<PullRequestTemplateList, ToolError> {
    let (templates, problems) =
        issues::list_pull_request_templates(call.ctx(), call.actor(), RepoRef::from(input.repository))
            .await?;
    Ok(PullRequestTemplateList {
        templates: templates
            .iter()
            .take(20)
            .map(|template| TemplateBrief::of(template, Some(LIST_CONTENT_BYTES)))
            .collect(),
        invalid: problems.into_iter().map(Into::into).collect(),
    })
}

async fn create_issue_from_template(
    call: ToolCall,
    input: CreateFromTemplateInput,
) -> Result<TemplateIssueCreated, ToolError> {
    let repo = RepoRef::from(input.repository);
    let template = issues::get_issue_template(call.ctx(), call.actor(), repo.clone(), &input.file).await?;
    let answers = FormAnswers(
        input
            .answers
            .into_iter()
            .map(|(key, answer)| {
                let answer = match answer {
                    AnswerArg::Text(text) => Answer::Text(text),
                    AnswerArg::Choices(list) => Answer::Choices(list),
                };
                (key, answer)
            })
            .collect(),
    );
    let made =
        issues::render_template_issue(&template, input.title.as_deref(), input.body.as_deref(), &answers)
            .map_err(|error| match error {
                // The answers are the tool's `answers` argument.
                cove_core::Error::Invalid { fields } => ToolError::from(cove_core::Error::Invalid { fields }),
                other => other.into(),
            })?;
    let issue = issues::create_issue(
        call.ctx(),
        call.actor(),
        CreateIssue {
            repo: repo.clone(),
            title: made.title,
            body: made.body,
        },
    )
    .await?;
    call.set_target(format!("issue:{}", issue.id.get()));
    let reference = IssueRef::new(repo, issue.number);
    let (mut labels_set, mut assignees_set, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    // Only those who write the issues unit may organize an issue: for the others this is skipped.
    for label in made.labels {
        match issues::add_issue_label(
            call.ctx(),
            call.actor(),
            reference.clone(),
            LabelRef::Name(label.clone()),
        )
        .await
        {
            Ok(_) => labels_set.push(label),
            Err(_) => skipped.push(format!("label {label}")),
        }
    }
    for assignee in made.assignees {
        let change = AssigneeChange {
            issue: reference.clone(),
            user: UserRef::Name(assignee.clone()),
        };
        match issues::add_assignee(call.ctx(), call.actor(), change).await {
            Ok(_) => assignees_set.push(assignee),
            Err(_) => skipped.push(format!("assignee {assignee}")),
        }
    }
    Ok(TemplateIssueCreated {
        number: issue.number,
        title: Untrusted::bounded(&issue.title, FIELD_BYTES),
        labels_set,
        assignees_set,
        skipped,
    })
}
