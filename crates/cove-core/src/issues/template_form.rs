//! Issue forms (E10.14): the answers to the fields of a form and the Markdown body they are turned into.
//! Ported from Gitea (MIT), modules/issue/template/template.go (`RenderToMarkdown`, `valuedField`,
//! `ValidateRequired`), see THIRD-PARTY-NOTICES.md.
//!
//! The body has, for every field that is written into it (`visible` has `content`; markdown fields never
//! are), the label as a heading and the answer below it:
//!
//! ```text
//! ### What happened?
//!
//! A bug happened!
//!
//! ### Version
//!
//! 1.0.3 (Edge)
//!
//! ### Code of Conduct
//!
//! - [x] I agree to follow this project's Code of Conduct
//! ```
//!
//! An empty input, textarea or dropdown is written as `_No response_`; a textarea with `render` is put in
//! a code fence of that language; a dropdown writes the chosen options joined by `, `; checkboxes write
//! one task list item per option.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::templates::{FieldKind, FormField, IssueTemplate};
use crate::error::{FieldError, codes};

/// The text of an empty answer (Gitea's).
const NO_RESPONSE: &str = "_No response_";
/// The longest answer of one field, in characters.
const ANSWER_MAX: usize = 65_536;

/// The answer to one field.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Answer {
    /// A text (input, textarea; for a dropdown or checkboxes one choice).
    Text(String),
    /// Choices of a dropdown or checkboxes: the labels of the options, or their positions from 0 as text.
    Choices(Vec<String>),
}

/// The answers to a form, by the key of the field (its `id`, or its position when it has none).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct FormAnswers(pub BTreeMap<String, Answer>);

impl FormAnswers {
    /// Answers from what a browser posts: the controls named `form-field-<key>` (input, textarea,
    /// dropdown: repeated for several choices) and `form-field-<key>-<position>` (a ticked checkbox),
    /// see [`FormField::control`]. Controls of unknown names are ignored.
    pub fn from_controls(template: &IssueTemplate, controls: &[(String, String)]) -> FormAnswers {
        let mut answers = BTreeMap::new();
        for field in &template.fields {
            match field.kind {
                FieldKind::Markdown => {}
                FieldKind::Input | FieldKind::Textarea => {
                    if let Some((_, value)) = controls.iter().find(|(name, _)| *name == field.control) {
                        answers.insert(field.key.clone(), Answer::Text(value.clone()));
                    }
                }
                FieldKind::Dropdown => {
                    let chosen: Vec<String> = controls
                        .iter()
                        .filter(|(name, _)| *name == field.control)
                        .map(|(_, value)| value.clone())
                        .collect();
                    if !chosen.is_empty() {
                        answers.insert(field.key.clone(), Answer::Choices(chosen));
                    }
                }
                FieldKind::Checkboxes => {
                    let ticked: Vec<String> = (0..field.options.len())
                        .filter(|position| {
                            let name = format!("{}-{position}", field.control);
                            controls
                                .iter()
                                .any(|(n, v)| *n == name && matches!(v.as_str(), "on" | "true" | "1"))
                        })
                        .map(|position| position.to_string())
                        .collect();
                    answers.insert(field.key.clone(), Answer::Choices(ticked));
                }
            }
        }
        FormAnswers(answers)
    }
}

/// The positions of the options an answer chooses; `None` when a choice names no option.
fn chosen(field: &FormField, answer: Option<&Answer>) -> Option<Vec<usize>> {
    let names: Vec<&str> = match answer {
        None => Vec::new(),
        Some(Answer::Text(text)) => vec![text.as_str()],
        Some(Answer::Choices(list)) => list.iter().map(String::as_str).collect(),
    };
    let mut positions = Vec::new();
    for name in names {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let position = name
            .parse::<usize>()
            .ok()
            .filter(|n| *n < field.options.len())
            .or_else(|| field.options.iter().position(|o| o.label == name))?;
        if !positions.contains(&position) {
            positions.push(position);
        }
    }
    positions.sort_unstable();
    Some(positions)
}

fn text_of<'a>(field: &'a FormField, answer: Option<&'a Answer>) -> &'a str {
    match answer {
        Some(Answer::Text(text)) => text,
        Some(Answer::Choices(list)) => list.first().map_or("", String::as_str),
        // A field the form does not show keeps its default.
        None if !field.in_form => &field.value,
        None => "",
    }
}

/// Fenced code block for `value` in the language `render`: the fence is longer than any run of backticks in
/// the value.
fn fenced(render: &str, value: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in value.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{render}\n{value}\n{fence}")
}

/// Checks the answers against the form (`required`, the number of an `is_number` input, answers that name
/// an option that does not exist) and writes the body. `Err` names the fields as `answers.<key>`
/// (a checkbox that has to be ticked: `answers.<key>`).
pub(super) fn render(template: &IssueTemplate, answers: &FormAnswers) -> Result<String, Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut body = String::new();
    for field in &template.fields {
        if field.kind == FieldKind::Markdown {
            continue;
        }
        let answer = answers.0.get(&field.key);
        let name = || format!("answers.{}", field.key);
        let mut part = String::new();
        match field.kind {
            FieldKind::Markdown => {}
            FieldKind::Input | FieldKind::Textarea => {
                let value = text_of(field, answer);
                if value.chars().count() > ANSWER_MAX {
                    errors.push(FieldError::new(name(), codes::TOO_LONG));
                    continue;
                }
                let blank = value.trim().is_empty();
                if blank && field.required {
                    errors.push(FieldError::new(name(), codes::REQUIRED));
                    continue;
                }
                if !blank && field.is_number && value.trim().parse::<f64>().is_err() {
                    errors.push(FieldError::new(name(), codes::INVALID));
                    continue;
                }
                part = if blank {
                    NO_RESPONSE.to_owned()
                } else if field.kind == FieldKind::Textarea && !field.render.is_empty() {
                    fenced(&field.render, value)
                } else {
                    value.to_owned()
                };
            }
            FieldKind::Dropdown => {
                let Some(mut positions) = chosen(field, answer) else {
                    errors.push(FieldError::new(name(), codes::INVALID));
                    continue;
                };
                if !field.multiple && positions.len() > 1 {
                    errors.push(FieldError::new(name(), codes::INVALID));
                    continue;
                }
                if positions.is_empty() && !field.in_form {
                    positions.extend(field.default);
                }
                if positions.is_empty() && field.required {
                    errors.push(FieldError::new(name(), codes::REQUIRED));
                    continue;
                }
                part = if positions.is_empty() {
                    NO_RESPONSE.to_owned()
                } else {
                    positions
                        .iter()
                        .map(|p| field.options[*p].label.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
            }
            FieldKind::Checkboxes => {
                let Some(positions) = chosen(field, answer) else {
                    errors.push(FieldError::new(name(), codes::INVALID));
                    continue;
                };
                if field
                    .options
                    .iter()
                    .enumerate()
                    .any(|(i, option)| option.required && !positions.contains(&i))
                {
                    errors.push(FieldError::new(name(), codes::REQUIRED));
                    continue;
                }
                part = field
                    .options
                    .iter()
                    .enumerate()
                    .map(|(i, option)| {
                        format!(
                            "- [{}] {}",
                            if positions.contains(&i) { 'x' } else { ' ' },
                            option.label
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
            }
        }
        if !field.in_content {
            continue;
        }
        if !field.label.is_empty() {
            body.push_str(&format!("### {}\n\n", field.label));
        }
        body.push_str(&part);
        body.push_str("\n\n");
    }
    if errors.is_empty() {
        Ok(body.trim_end().to_owned() + "\n")
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::issues::template_parse::parse_template;

    const FORM: &str = r#"name: Bug Report
about: File a bug report
body:
  - type: markdown
    attributes:
      value: Thanks!
  - type: input
    id: contact
    attributes:
      label: Contact Details
  - type: textarea
    id: what
    attributes:
      label: What happened?
    validations:
      required: true
  - type: dropdown
    id: version
    attributes:
      label: Version
      options: [1.0.2 (Default), 1.0.3 (Edge)]
      default: 0
  - type: dropdown
    id: browsers
    attributes:
      label: Browsers
      multiple: true
      options: [Firefox, Chrome, Safari]
  - type: textarea
    id: logs
    attributes:
      label: Logs
      render: shell
  - type: input
    id: count
    attributes:
      label: Count
    validations:
      is_number: true
  - type: checkboxes
    id: terms
    attributes:
      label: Code of Conduct
      options:
        - label: I agree
          required: true
        - label: Send me mail
"#;

    fn template() -> IssueTemplate {
        parse_template("bug.yml", FORM.as_bytes(), false).ok().unwrap()
    }

    fn answers(pairs: &[(&str, Answer)]) -> FormAnswers {
        FormAnswers(pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect())
    }

    fn text(value: &str) -> Answer {
        Answer::Text(value.to_owned())
    }

    fn choices(values: &[&str]) -> Answer {
        Answer::Choices(values.iter().map(|v| (*v).to_owned()).collect())
    }

    #[test]
    fn answers_become_the_body_like_gitea_writes_it() {
        let body = render(
            &template(),
            &answers(&[
                ("what", text("It crashed")),
                ("version", text("1")),
                ("browsers", choices(&["Firefox", "2"])),
                ("logs", text("a ``` b")),
                ("terms", choices(&["0"])),
            ]),
        )
        .unwrap();
        assert_eq!(
            body,
            "### Contact Details\n\n_No response_\n\n### What happened?\n\nIt crashed\n\n### Version\n\n1.0.3 (Edge)\n\n### Browsers\n\nFirefox, Safari\n\n### Logs\n\n````shell\na ``` b\n````\n\n### Count\n\n_No response_\n\n### Code of Conduct\n\n- [x] I agree\n- [ ] Send me mail\n"
        );
    }

    #[test]
    fn required_answers_and_wrong_choices_are_refused_by_field() {
        let errors = render(&template(), &answers(&[])).unwrap_err();
        let fields: Vec<_> = errors.iter().map(|e| (e.field.as_ref(), e.code)).collect();
        // What happened and the required checkbox; the optional fields are fine.
        assert_eq!(
            fields,
            [
                ("answers.what", codes::REQUIRED),
                ("answers.terms", codes::REQUIRED)
            ]
        );
        let errors = render(
            &template(),
            &answers(&[
                ("what", text("x")),
                ("terms", choices(&["I agree"])),
                ("version", choices(&["1.0.2 (Default)", "1.0.3 (Edge)"])),
                ("browsers", choices(&["Opera"])),
                ("count", text("many")),
            ]),
        )
        .unwrap_err();
        let fields: Vec<_> = errors.iter().map(|e| (e.field.as_ref(), e.code)).collect();
        assert_eq!(
            fields,
            [
                ("answers.version", codes::INVALID),
                ("answers.browsers", codes::INVALID),
                ("answers.count", codes::INVALID)
            ]
        );
    }

    #[test]
    fn browser_controls_become_answers() {
        let t = template();
        let controls: Vec<(String, String)> = [
            ("form-field-what", "text"),
            ("form-field-version", "0"),
            ("form-field-browsers", "0"),
            ("form-field-browsers", "2"),
            ("form-field-terms-0", "on"),
            ("form-field-terms-1", "off"),
            ("form-field-unknown", "x"),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
        let answers = FormAnswers::from_controls(&t, &controls);
        assert_eq!(answers.0["what"], text("text"));
        assert_eq!(answers.0["browsers"], choices(&["0", "2"]));
        assert_eq!(answers.0["terms"], choices(&["0"]));
        assert!(!answers.0.contains_key("unknown"));
        let body = render(&t, &answers).unwrap();
        assert!(body.contains("### Browsers\n\nFirefox, Safari\n"));
        assert!(body.contains("- [x] I agree\n- [ ] Send me mail"));
    }

    #[test]
    fn answers_deserialize_from_text_and_lists() {
        let parsed: FormAnswers = serde_json::from_str(r#"{"what": "x", "browsers": ["Firefox"]}"#).unwrap();
        assert_eq!(parsed.0["what"], text("x"));
        assert_eq!(parsed.0["browsers"], choices(&["Firefox"]));
    }

    #[test]
    fn fields_not_in_the_body_stay_out_of_it() {
        let source = "name: n\nabout: a\nbody:\n  - type: input\n    id: secret\n    visible: [form]\n    attributes: {label: Secret}\n  - type: input\n    id: shown\n    attributes: {label: Shown}\n";
        let t = parse_template("f.yml", source.as_bytes(), false).ok().unwrap();
        let body = render(&t, &answers(&[("secret", text("x")), ("shown", text("y"))])).unwrap();
        assert_eq!(body, "### Shown\n\ny\n");
    }
}
