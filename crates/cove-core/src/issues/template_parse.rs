//! Parsing of template files (E10.14): Markdown with front matter, YAML issue forms and `config.yml`.
//! Ported from Gitea (MIT), modules/issue/template/template.go (`Unmarshal`, `validateMarkdown`,
//! `validateYaml`) and modules/structs/issue.go, see THIRD-PARTY-NOTICES.md.
//!
//! YAML is read with `yaml-rust2`, which keeps aliases as references instead of expanding them, so a
//! template cannot blow up in memory; aliases are refused as invalid.

use yaml_rust2::{Yaml, YamlLoader};

use super::templates::{
    ContactLink, FieldKind, FormField, FormOption, IssueTemplate, TemplateConfig, TemplateKind,
    TemplateProblem,
};
use crate::error::codes;

/// Something wrong in a template file: a code and where.
pub(super) struct Problem {
    code: &'static str,
    path: String,
}

impl Problem {
    fn new(code: &'static str, path: impl Into<String>) -> Self {
        Self {
            code,
            path: path.into(),
        }
    }

    pub(super) fn in_file(self, file: &str) -> TemplateProblem {
        TemplateProblem {
            file: file.to_owned(),
            code: self.code,
            path: self.path,
        }
    }
}

/// The settings of a valid `config.yml`.
pub(super) struct ParsedConfig(pub(super) TemplateConfig);

/// The most characters of the text fields of a template (name, about, label, ...): a safety bound.
const TEXT_MAX: usize = 4_000;
/// The most fields in a form and options in one field.
const FIELDS_MAX: usize = 50;
const OPTIONS_MAX: usize = 100;

fn root(source: &str) -> Result<Yaml, Problem> {
    let mut documents = YamlLoader::load_from_str(source).map_err(|_| Problem::new(codes::INVALID, ""))?;
    if documents.is_empty() {
        return Err(Problem::new(codes::REQUIRED, ""));
    }
    Ok(documents.swap_remove(0))
}

/// A scalar as text: strings, and numbers and booleans written as such.
fn scalar(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(n) => Some(n.to_string()),
        Yaml::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

/// A text field: absent or null is empty; a scalar is its text; anything else is invalid.
fn text(map: &Yaml, key: &str, path: &str) -> Result<String, Problem> {
    let value = &map[key];
    if value.is_badvalue() || value.is_null() {
        return Ok(String::new());
    }
    let text = scalar(value).ok_or_else(|| Problem::new(codes::INVALID, format!("{path}{key}")))?;
    if text.chars().count() > TEXT_MAX * 4 {
        return Err(Problem::new(codes::TOO_LONG, format!("{path}{key}")));
    }
    Ok(text)
}

fn flag(map: &Yaml, key: &str, path: &str) -> Result<Option<bool>, Problem> {
    let value = &map[key];
    match value {
        Yaml::BadValue | Yaml::Null => Ok(None),
        Yaml::Boolean(b) => Ok(Some(*b)),
        _ => Err(Problem::new(codes::INVALID, format!("{path}{key}"))),
    }
}

/// A list of names given as a list or as one comma separated string (Gitea's `IssueTemplateStringSlice`).
fn names(map: &Yaml, key: &str) -> Result<Vec<String>, Problem> {
    let value = &map[key];
    let mut out: Vec<String> = match value {
        Yaml::BadValue | Yaml::Null => Vec::new(),
        Yaml::Array(items) => items
            .iter()
            .map(|item| scalar(item).ok_or_else(|| Problem::new(codes::INVALID, key)))
            .collect::<Result<_, _>>()?,
        other => scalar(other)
            .ok_or_else(|| Problem::new(codes::INVALID, key))?
            .split(',')
            .map(str::to_owned)
            .collect(),
    };
    for name in &mut out {
        *name = name.trim().to_owned();
    }
    out.retain(|name| !name.is_empty());
    if out.iter().any(|name| name.chars().count() > 255) || out.len() > 50 {
        return Err(Problem::new(codes::TOO_LONG, key));
    }
    Ok(out)
}

/// Splits a Markdown file into its front matter and the rest: `---` on the first line, the YAML, `---`.
fn front_matter(source: &str) -> Option<(&str, &str)> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let rest = source.strip_prefix("---")?;
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']).trim_end() == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// The name of a file without its directory and extension.
fn stem(file: &str) -> String {
    let name = file.rsplit('/').next().unwrap_or(file);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem).to_owned()
}

/// Parses the template `file` (`.md`, `.yaml` or `.yml`). With `lenient`, a Markdown file without front
/// matter is a template without a name or about (single `ISSUE_TEMPLATE.md` files); otherwise `name` and
/// `about` are required, as Gitea requires for the files of a template directory.
pub(super) fn parse_template(file: &str, data: &[u8], lenient: bool) -> Result<IssueTemplate, Problem> {
    let source = std::str::from_utf8(data).map_err(|_| Problem::new(codes::INVALID, ""))?;
    let is_markdown = file
        .rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
    if is_markdown {
        parse_markdown(file, source, lenient)
    } else {
        parse_form(file, source)
    }
}

fn parse_markdown(file: &str, source: &str, lenient: bool) -> Result<IssueTemplate, Problem> {
    let (meta, content) = match front_matter(source) {
        Some((meta, content)) => (
            root(meta).or_else(|p| {
                if meta.trim().is_empty() {
                    Ok(Yaml::Null)
                } else {
                    Err(p)
                }
            })?,
            content,
        ),
        None if lenient => (Yaml::Null, source),
        None => return Err(Problem::new(codes::REQUIRED, "front_matter")),
    };
    let meta_map = if meta.is_null() {
        Yaml::Null
    } else if meta.as_hash().is_some() {
        meta
    } else {
        return Err(Problem::new(codes::INVALID, "front_matter"));
    };
    let name = text(&meta_map, "name", "")?;
    let about = text(&meta_map, "about", "")?;
    if !lenient {
        if name.trim().is_empty() {
            return Err(Problem::new(codes::REQUIRED, "name"));
        }
        if about.trim().is_empty() {
            return Err(Problem::new(codes::REQUIRED, "about"));
        }
    }
    let git_ref = Some(text(&meta_map, "ref", "")?).filter(|r| !r.is_empty());
    Ok(IssueTemplate {
        file: file.to_owned(),
        kind: TemplateKind::Markdown,
        name: if name.trim().is_empty() {
            stem(file)
        } else {
            name.trim().to_owned()
        },
        about: about.trim().to_owned(),
        title: text(&meta_map, "title", "")?,
        labels: names(&meta_map, "labels")?,
        assignees: names(&meta_map, "assignees")?,
        git_ref,
        content: content.trim_start_matches(['\r', '\n']).to_owned(),
        fields: Vec::new(),
    })
}

fn parse_form(file: &str, source: &str) -> Result<IssueTemplate, Problem> {
    let doc = root(source)?;
    if doc.as_hash().is_none() {
        return Err(Problem::new(codes::INVALID, ""));
    }
    let name = text(&doc, "name", "")?;
    let about = text(&doc, "about", "")?;
    // `description` is GitHub's name for `about`.
    let about = if about.trim().is_empty() {
        text(&doc, "description", "")?
    } else {
        about
    };
    if name.trim().is_empty() {
        return Err(Problem::new(codes::REQUIRED, "name"));
    }
    if about.trim().is_empty() {
        return Err(Problem::new(codes::REQUIRED, "about"));
    }
    let body = match &doc["body"] {
        Yaml::Array(items) if !items.is_empty() => items,
        Yaml::BadValue | Yaml::Null | Yaml::Array(_) => return Err(Problem::new(codes::REQUIRED, "body")),
        _ => return Err(Problem::new(codes::INVALID, "body")),
    };
    if body.len() > FIELDS_MAX {
        return Err(Problem::new(codes::TOO_LONG, "body"));
    }
    let mut fields = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    for (index, item) in body.iter().enumerate() {
        let field = parse_field(item, index)?;
        if let Some(id) = &field.id {
            if ids.contains(id) {
                return Err(Problem::new(codes::ALREADY_EXISTS, format!("body[{index}].id")));
            }
            ids.push(id.clone());
        }
        fields.push(field);
    }
    Ok(IssueTemplate {
        file: file.to_owned(),
        kind: TemplateKind::Form,
        name: name.trim().to_owned(),
        about: about.trim().to_owned(),
        title: text(&doc, "title", "")?,
        labels: names(&doc, "labels")?,
        assignees: names(&doc, "assignees")?,
        git_ref: Some(text(&doc, "ref", "")?).filter(|r| !r.is_empty()),
        content: String::new(),
        fields,
    })
}

fn parse_field(item: &Yaml, index: usize) -> Result<FormField, Problem> {
    let at = |part: &str| format!("body[{index}]{part}");
    if item.as_hash().is_none() {
        return Err(Problem::new(codes::INVALID, at("")));
    }
    let kind = match text(item, "type", &at("."))?.as_str() {
        "markdown" => FieldKind::Markdown,
        "textarea" => FieldKind::Textarea,
        "input" => FieldKind::Input,
        "dropdown" => FieldKind::Dropdown,
        "checkboxes" => FieldKind::Checkboxes,
        "" => return Err(Problem::new(codes::REQUIRED, at(".type"))),
        _ => return Err(Problem::new(codes::UNKNOWN, at(".type"))),
    };
    let id = Some(text(item, "id", &at("."))?).filter(|id| !id.is_empty());
    if let Some(id) = &id
        && !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(Problem::new(codes::INVALID, at(".id")));
    }
    let attributes = &item["attributes"];
    let attr_path = at(".attributes.");
    if !attributes.is_badvalue() && !attributes.is_null() && attributes.as_hash().is_none() {
        return Err(Problem::new(codes::INVALID, at(".attributes")));
    }
    let validations = &item["validations"];
    let valid_path = at(".validations.");
    if !validations.is_badvalue() && !validations.is_null() && validations.as_hash().is_none() {
        return Err(Problem::new(codes::INVALID, at(".validations")));
    }
    let key = id.clone().unwrap_or_else(|| index.to_string());
    let mut field = FormField {
        kind,
        id,
        control: format!("form-field-{key}"),
        key,
        label: text(attributes, "label", &attr_path)?.trim().to_owned(),
        description: text(attributes, "description", &attr_path)?.trim().to_owned(),
        placeholder: text(attributes, "placeholder", &attr_path)?,
        value: text(attributes, "value", &attr_path)?,
        render: text(attributes, "render", &attr_path)?.trim().to_owned(),
        options: Vec::new(),
        multiple: flag(attributes, "multiple", &attr_path)?.unwrap_or(false),
        default: None,
        required: flag(validations, "required", &valid_path)?.unwrap_or(false),
        is_number: flag(validations, "is_number", &valid_path)?.unwrap_or(false),
        in_form: true,
        in_content: kind != FieldKind::Markdown,
    };
    // `visible`: where the field shows; markdown only in the form.
    match &item["visible"] {
        Yaml::BadValue | Yaml::Null => {}
        Yaml::Array(places) => {
            let mut form = false;
            let mut content = false;
            for place in places {
                match scalar(place).as_deref() {
                    Some("form") => form = true,
                    Some("content") => content = true,
                    _ => return Err(Problem::new(codes::UNKNOWN, at(".visible"))),
                }
            }
            if kind == FieldKind::Markdown && content {
                return Err(Problem::new(codes::NOT_ALLOWED, at(".visible")));
            }
            field.in_form = form;
            field.in_content = content;
        }
        _ => return Err(Problem::new(codes::INVALID, at(".visible"))),
    }
    let needs_label = |field: &FormField| {
        if field.label.is_empty() {
            Err(Problem::new(codes::REQUIRED, at(".attributes.label")))
        } else {
            Ok(())
        }
    };
    match kind {
        FieldKind::Markdown => {
            if field.value.trim().is_empty() {
                return Err(Problem::new(codes::REQUIRED, at(".attributes.value")));
            }
            field.required = false;
        }
        FieldKind::Textarea | FieldKind::Input => needs_label(&field)?,
        FieldKind::Dropdown => {
            needs_label(&field)?;
            field.options = options(&attributes["options"], index, false)?;
            let mut seen = Vec::new();
            for option in &field.options {
                if seen.contains(&&option.label) {
                    return Err(Problem::new(codes::ALREADY_EXISTS, at(".attributes.options")));
                }
                seen.push(&option.label);
            }
            field.default = match &attributes["default"] {
                Yaml::BadValue | Yaml::Null => None,
                Yaml::Integer(n) => {
                    let position = usize::try_from(*n)
                        .ok()
                        .filter(|n| *n < field.options.len())
                        .ok_or_else(|| Problem::new(codes::OUT_OF_RANGE, at(".attributes.default")))?;
                    Some(position)
                }
                _ => return Err(Problem::new(codes::INVALID, at(".attributes.default"))),
            };
        }
        FieldKind::Checkboxes => {
            needs_label(&field)?;
            field.options = options(&attributes["options"], index, true)?;
        }
    }
    Ok(field)
}

fn options(list: &Yaml, index: usize, objects: bool) -> Result<Vec<FormOption>, Problem> {
    let path = format!("body[{index}].attributes.options");
    let items = match list {
        Yaml::Array(items) if !items.is_empty() => items,
        Yaml::BadValue | Yaml::Null | Yaml::Array(_) => return Err(Problem::new(codes::REQUIRED, path)),
        _ => return Err(Problem::new(codes::INVALID, path)),
    };
    if items.len() > OPTIONS_MAX {
        return Err(Problem::new(codes::TOO_LONG, path));
    }
    items
        .iter()
        .enumerate()
        .map(|(n, item)| {
            let at = format!("{path}[{n}]");
            let (label, required) = if objects {
                if item.as_hash().is_none() {
                    return Err(Problem::new(codes::INVALID, at));
                }
                (
                    text(item, "label", &format!("{at}."))?,
                    flag(item, "required", &format!("{at}."))?.unwrap_or(false),
                )
            } else {
                (
                    scalar(item).ok_or_else(|| Problem::new(codes::INVALID, at.clone()))?,
                    false,
                )
            };
            let label = label.trim().to_owned();
            if label.is_empty() {
                return Err(Problem::new(codes::REQUIRED, at));
            }
            Ok(FormOption { label, required })
        })
        .collect()
}

/// Parses `config.yml`: `blank_issues_enabled` (default true) and `contact_links` (`name`, `url`, `about`
/// each required; the address `http` or `https`).
pub(super) fn parse_config(data: &[u8]) -> Result<ParsedConfig, Problem> {
    let source = std::str::from_utf8(data).map_err(|_| Problem::new(codes::INVALID, ""))?;
    let doc = match root(source) {
        Ok(doc) => doc,
        // An empty file is the default configuration.
        Err(p) if source.trim().is_empty() && p.code == codes::REQUIRED => {
            return Ok(ParsedConfig(TemplateConfig::default()));
        }
        Err(p) => return Err(p),
    };
    if doc.as_hash().is_none() {
        return Err(Problem::new(codes::INVALID, ""));
    }
    let blank = flag(&doc, "blank_issues_enabled", "")?.unwrap_or(true);
    let mut links = Vec::new();
    match &doc["contact_links"] {
        Yaml::BadValue | Yaml::Null => {}
        Yaml::Array(items) => {
            if items.len() > 20 {
                return Err(Problem::new(codes::TOO_LONG, "contact_links"));
            }
            for (n, item) in items.iter().enumerate() {
                let at = format!("contact_links[{n}]");
                if item.as_hash().is_none() {
                    return Err(Problem::new(codes::INVALID, at));
                }
                let field = |key: &str| -> Result<String, Problem> {
                    let value = text(item, key, &format!("{at}."))?.trim().to_owned();
                    if value.is_empty() {
                        Err(Problem::new(codes::REQUIRED, format!("{at}.{key}")))
                    } else {
                        Ok(value)
                    }
                };
                let url = field("url")?;
                let scheme = url
                    .split_once("://")
                    .map(|(scheme, _)| scheme.to_ascii_lowercase());
                if !matches!(scheme.as_deref(), Some("http" | "https")) {
                    return Err(Problem::new(codes::INVALID, format!("{at}.url")));
                }
                links.push(ContactLink {
                    name: field("name")?,
                    url,
                    about: field("about")?,
                });
            }
        }
        _ => return Err(Problem::new(codes::INVALID, "contact_links")),
    }
    Ok(ParsedConfig(TemplateConfig {
        blank_issues_enabled: blank,
        contact_links: links,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Markdown example of Gitea's documentation ("Issue and Pull Request templates").
    const GITEA_MARKDOWN: &str = "---\n\nname: \"Template Name\"\nabout: \"This template is for testing!\"\ntitle: \"[TEST] \"\nlabels:\n  - bug\n  - \"help wanted\"\nref: \"main\"\n\n---\nThis is the template!\n";

    /// The issue form example of Gitea's documentation.
    const GITEA_FORM: &str = r#"name: Bug Report
about: File a bug report
title: "[Bug]: "
labels: ["Kind/Bug"]
assignees: ["user1"]
body:
  - type: markdown
    attributes:
      value: |
        Thanks for taking the time to fill out this bug report!
  - type: input
    id: contact
    attributes:
      label: Contact Details
      description: How can we get in touch with you if we need more info?
      placeholder: ex. email@example.com
    validations:
      required: false
  - type: textarea
    id: what-happened
    attributes:
      label: What happened?
      description: Also tell us, what did you expect to happen?
      placeholder: Tell us what you see!
      value: "A bug happened!"
    validations:
      required: true
  - type: dropdown
    id: version
    attributes:
      label: Version
      description: What version of our software are you running?
      options:
        - 1.0.2 (Default)
        - 1.0.3 (Edge)
      default: 0
    validations:
      required: true
  - type: dropdown
    id: browsers
    attributes:
      label: What browsers are you seeing the problem on?
      multiple: true
      options:
        - Firefox
        - Chrome
        - Safari
        - Microsoft Edge
  - type: textarea
    id: logs
    attributes:
      label: Relevant log output
      description: Please copy and paste any relevant log output. This will be automatically formatted into code, so no need for backticks.
      render: shell
  - type: checkboxes
    id: terms
    attributes:
      label: Code of Conduct
      description: By submitting this issue, you agree to follow our [Code of Conduct](https://example.com)
      options:
        - label: I agree to follow this project's Code of Conduct
          required: true
"#;

    #[test]
    fn the_markdown_example_of_the_documentation_parses() {
        let t = parse_template(".gitea/ISSUE_TEMPLATE/t.md", GITEA_MARKDOWN.as_bytes(), false)
            .ok()
            .unwrap();
        assert_eq!(t.kind, TemplateKind::Markdown);
        assert_eq!(t.name, "Template Name");
        assert_eq!(t.about, "This template is for testing!");
        assert_eq!(t.title, "[TEST] ");
        assert_eq!(t.labels, ["bug", "help wanted"]);
        assert_eq!(t.git_ref.as_deref(), Some("main"));
        assert_eq!(t.content, "This is the template!\n");
    }

    #[test]
    fn labels_and_assignees_may_be_a_comma_separated_text() {
        let source = "---\nname: n\nabout: a\nlabels: bug, help wanted ,\nassignees: alice,bob\n---\nbody";
        let t = parse_template("d/x.md", source.as_bytes(), false).ok().unwrap();
        assert_eq!(t.labels, ["bug", "help wanted"]);
        assert_eq!(t.assignees, ["alice", "bob"]);
    }

    #[test]
    fn a_template_in_a_directory_needs_front_matter_name_and_about() {
        let missing = |source: &str| {
            parse_template("d/x.md", source.as_bytes(), false)
                .err()
                .map(|p| (p.code, p.path))
        };
        assert_eq!(
            missing("just text"),
            Some((codes::REQUIRED, "front_matter".to_owned()))
        );
        assert_eq!(
            missing("---\nabout: a\n---\n"),
            Some((codes::REQUIRED, "name".to_owned()))
        );
        assert_eq!(
            missing("---\nname: n\n---\n"),
            Some((codes::REQUIRED, "about".to_owned()))
        );
        assert_eq!(
            missing("---\nname: [oops\n---\n"),
            Some((codes::INVALID, String::new()))
        );
    }

    #[test]
    fn a_single_file_may_have_no_front_matter() {
        let t = parse_template("ISSUE_TEMPLATE.md", b"## Describe\n\nSteps", true)
            .ok()
            .unwrap();
        assert_eq!(t.name, "ISSUE_TEMPLATE");
        assert_eq!(t.content, "## Describe\n\nSteps");
    }

    #[test]
    fn the_form_example_of_the_documentation_parses_into_typed_fields() {
        let t = parse_template(".gitea/ISSUE_TEMPLATE/bug.yaml", GITEA_FORM.as_bytes(), false)
            .ok()
            .unwrap();
        assert_eq!(t.kind, TemplateKind::Form);
        assert_eq!(t.name, "Bug Report");
        assert_eq!(t.about, "File a bug report");
        assert_eq!(t.labels, ["Kind/Bug"]);
        assert_eq!(t.assignees, ["user1"]);
        let kinds: Vec<_> = t.fields.iter().map(|f| f.kind).collect();
        assert_eq!(
            kinds,
            [
                FieldKind::Markdown,
                FieldKind::Input,
                FieldKind::Textarea,
                FieldKind::Dropdown,
                FieldKind::Dropdown,
                FieldKind::Textarea,
                FieldKind::Checkboxes
            ]
        );
        // Markdown fields without an id are addressed by their position; the others by their id.
        assert_eq!(t.fields[0].control, "form-field-0");
        assert_eq!(t.fields[2].control, "form-field-what-happened");
        assert!(!t.fields[0].in_content && t.fields[0].in_form);
        assert!(t.fields[2].required && !t.fields[1].required);
        assert_eq!(t.fields[3].default, Some(0));
        assert!(t.fields[4].multiple && t.fields[4].options.len() == 4);
        assert_eq!(t.fields[5].render, "shell");
        assert!(t.fields[6].options[0].required);
        assert_eq!(t.fields[2].value, "A bug happened!");
    }

    fn form_problem(source: &str) -> (&'static str, String) {
        let p = parse_template("f.yml", source.as_bytes(), false).err().unwrap();
        (p.code, p.path)
    }

    #[test]
    fn invalid_forms_are_refused_with_the_place_of_the_problem() {
        let head = "name: n\nabout: a\nbody:\n";
        assert_eq!(
            form_problem("about: a\nbody: []\n"),
            (codes::REQUIRED, "name".into())
        );
        assert_eq!(
            form_problem("name: n\nbody: []\n"),
            (codes::REQUIRED, "about".into())
        );
        assert_eq!(
            form_problem("name: n\nabout: a\n"),
            (codes::REQUIRED, "body".into())
        );
        assert_eq!(
            form_problem(&format!("{head}  - type: nope\n")),
            (codes::UNKNOWN, "body[0].type".into())
        );
        assert_eq!(
            form_problem(&format!("{head}  - type: input\n    attributes: {{}}\n")),
            (codes::REQUIRED, "body[0].attributes.label".into())
        );
        assert_eq!(
            form_problem(&format!("{head}  - type: markdown\n    attributes: {{}}\n")),
            (codes::REQUIRED, "body[0].attributes.value".into())
        );
        assert_eq!(
            form_problem(&format!(
                "{head}  - type: input\n    id: a b\n    attributes: {{label: x}}\n"
            )),
            (codes::INVALID, "body[0].id".into())
        );
        assert_eq!(
            form_problem(&format!(
                "{head}  - type: input\n    id: a\n    attributes: {{label: x}}\n  - type: input\n    id: a\n    attributes: {{label: y}}\n"
            )),
            (codes::ALREADY_EXISTS, "body[1].id".into())
        );
        assert_eq!(
            form_problem(&format!(
                "{head}  - type: dropdown\n    attributes: {{label: x, options: [a, a]}}\n"
            )),
            (codes::ALREADY_EXISTS, "body[0].attributes.options".into())
        );
        assert_eq!(
            form_problem(&format!(
                "{head}  - type: dropdown\n    attributes: {{label: x, options: [a, b], default: 2}}\n"
            )),
            (codes::OUT_OF_RANGE, "body[0].attributes.default".into())
        );
        assert_eq!(
            form_problem(&format!(
                "{head}  - type: checkboxes\n    attributes: {{label: x, options: []}}\n"
            )),
            (codes::REQUIRED, "body[0].attributes.options".into())
        );
        assert_eq!(
            form_problem(&format!(
                "{head}  - type: markdown\n    visible: [content]\n    attributes: {{value: v}}\n"
            )),
            (codes::NOT_ALLOWED, "body[0].visible".into())
        );
    }

    #[test]
    fn aliases_do_not_expand() {
        // A "billion laughs" file parses to a tree of references, not to gigabytes.
        let source = "name: n\nabout: a\nx: &a [1,2,3,4,5,6,7,8,9]\ny: &b [*a,*a,*a,*a,*a,*a,*a,*a,*a]\nz: &c [*b,*b,*b,*b,*b,*b,*b,*b,*b]\nbody: *c\n";
        let result = parse_template("f.yml", source.as_bytes(), false);
        assert!(result.is_err());
    }

    #[test]
    fn the_configuration_example_of_the_documentation_parses() {
        let source = "blank_issues_enabled: true\ncontact_links:\n  - name: Gitea\n    url: https://gitea.com\n    about: Visit the Gitea Website\n";
        let ParsedConfig(config) = parse_config(source.as_bytes()).ok().unwrap();
        assert!(config.blank_issues_enabled);
        assert_eq!(config.contact_links.len(), 1);
        assert_eq!(config.contact_links[0].url, "https://gitea.com");
        let ParsedConfig(empty) = parse_config(b"").ok().unwrap();
        assert_eq!(empty, TemplateConfig::default());
        let ParsedConfig(off) = parse_config(b"blank_issues_enabled: false\n").ok().unwrap();
        assert!(!off.blank_issues_enabled);
    }

    #[test]
    fn contact_links_need_all_fields_and_a_web_address() {
        let bad = |source: &str| parse_config(source.as_bytes()).err().map(|p| (p.code, p.path));
        assert_eq!(
            bad("contact_links:\n  - name: n\n    about: a\n    url: javascript://x\n"),
            Some((codes::INVALID, "contact_links[0].url".into()))
        );
        assert_eq!(
            bad("contact_links:\n  - name: n\n    url: https://x\n"),
            Some((codes::REQUIRED, "contact_links[0].about".into()))
        );
        assert_eq!(
            bad("blank_issues_enabled: 7\n"),
            Some((codes::INVALID, "blank_issues_enabled".into()))
        );
    }
}
