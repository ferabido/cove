//! The query language of the global search (E16.1): free text plus qualifiers.
//!
//! | Qualifier | Meaning | Applies to |
//! |---|---|---|
//! | `repo:owner/name` | only this repository | repositories, issues, pull requests, code |
//! | `owner:name` (also `user:`, `org:`) | only repositories of this owner | repositories, code |
//! | `is:open`, `is:closed`, `is:merged` | the state | issues, pull requests |
//! | `is:issue`, `is:pr` (or `is:pull`) | only issues, only pull requests | issues, pull requests |
//! | `author:name` | opened by this user | issues, pull requests |
//! | `assignee:name` | assigned to this user | issues, pull requests |
//! | `mentions:name` | mentions this user | issues, pull requests |
//! | `label:name` | carries this label (repeatable, all must match) | issues, pull requests |
//! | `milestone:title` | in this milestone | issues, pull requests |
//! | `language:name`, `path:text` | language or path of a file | code |
//!
//! A value with spaces is quoted: `label:"good first issue"`. Words of free text are separated by spaces;
//! a quoted phrase stays one unit. A word with a colon that is not a known qualifier (a URL, `foo:bar`) is
//! plain text. A known qualifier without a value is plain text too. Qualifiers a kind of result cannot
//! have make that kind empty (users have no labels): the search page then shows no hits there, never an
//! error. Names are matched without regard to case.

use crate::error::{Error, codes};

/// The longest query, in characters.
pub const QUERY_MAX_LEN: usize = 200;

/// The most qualifiers of one query.
pub const QUALIFIERS_MAX: usize = 20;

/// A state asked for with `is:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsState {
    /// `is:open`.
    Open,
    /// `is:closed`.
    Closed,
    /// `is:merged`.
    Merged,
}

/// A kind asked for with `is:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IsKind {
    /// `is:issue`.
    Issue,
    /// `is:pr`.
    PullRequest,
}

/// A query taken apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedQuery {
    /// What is left after the qualifiers, words separated by one space.
    pub text: String,
    /// `repo:owner/name`: `(owner, name)`, lowercase.
    pub repo: Option<(String, String)>,
    /// `owner:`, `user:` or `org:`, lowercase.
    pub owner: Option<String>,
    /// `is:open`, `is:closed`, `is:merged`; the last one wins.
    pub state: Option<IsState>,
    /// `is:issue`, `is:pr`; the last one wins.
    pub kind: Option<IsKind>,
    /// `author:`.
    pub author: Option<String>,
    /// `assignee:`.
    pub assignee: Option<String>,
    /// `mentions:`.
    pub mentions: Option<String>,
    /// `label:` (every one).
    pub labels: Vec<String>,
    /// `milestone:`.
    pub milestone: Option<String>,
    /// `language:`.
    pub language: Option<String>,
    /// `path:`.
    pub path: Option<String>,
}

impl ParsedQuery {
    /// A qualifier only issues and pull requests have is present.
    pub fn has_issue_qualifiers(&self) -> bool {
        self.state.is_some()
            || self.kind.is_some()
            || self.author.is_some()
            || self.assignee.is_some()
            || self.mentions.is_some()
            || !self.labels.is_empty()
            || self.milestone.is_some()
    }

    /// A qualifier only code has is present.
    pub fn has_code_qualifiers(&self) -> bool {
        self.language.is_some() || self.path.is_some()
    }

    /// The query is nothing but qualifiers and text of no letters: it asks for no text.
    pub fn is_blank(&self) -> bool {
        self.text.is_empty()
    }
}

/// Splits `input` into words; a quoted part (`"..."`) is kept together, also after `name:`.
fn tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut had_quote = false;
    for c in input.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                had_quote = true;
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() || had_quote {
                    out.push(std::mem::take(&mut current));
                    had_quote = false;
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() || had_quote {
        out.push(current);
    }
    out
}

/// Takes a query apart. `Invalid` on `query` (`too_long`) when it is over [`QUERY_MAX_LEN`] characters or
/// has more than [`QUALIFIERS_MAX`] qualifiers.
pub fn parse(input: &str) -> Result<ParsedQuery, Error> {
    let input = input.trim();
    if input.chars().count() > QUERY_MAX_LEN {
        return Err(Error::invalid("query", codes::TOO_LONG));
    }
    let mut parsed = ParsedQuery::default();
    let mut words: Vec<String> = Vec::new();
    let mut qualifiers = 0usize;
    for token in tokens(input) {
        let Some((name, value)) = token.split_once(':') else {
            words.push(token);
            continue;
        };
        let value = value.trim();
        let name_lower = name.to_ascii_lowercase();
        if value.is_empty() || !apply(&mut parsed, &name_lower, value) {
            words.push(token);
            continue;
        }
        qualifiers += 1;
        if qualifiers > QUALIFIERS_MAX {
            return Err(Error::invalid("query", codes::TOO_LONG));
        }
    }
    parsed.text = words.join(" ");
    Ok(parsed)
}

/// Applies `name:value`; `false` when `name` is no qualifier or the value is not valid for it (the token
/// is then plain text).
fn apply(parsed: &mut ParsedQuery, name: &str, value: &str) -> bool {
    let lower = value.to_lowercase();
    match name {
        "repo" => match lower.split_once('/') {
            Some((owner, repo)) if !owner.is_empty() && !repo.is_empty() => {
                parsed.repo = Some((owner.to_owned(), repo.to_owned()));
                true
            }
            _ => false,
        },
        "owner" | "user" | "org" => {
            parsed.owner = Some(lower);
            true
        }
        "is" => match lower.as_str() {
            "open" => {
                parsed.state = Some(IsState::Open);
                true
            }
            "closed" => {
                parsed.state = Some(IsState::Closed);
                true
            }
            "merged" => {
                parsed.state = Some(IsState::Merged);
                true
            }
            "issue" => {
                parsed.kind = Some(IsKind::Issue);
                true
            }
            "pr" | "pull" | "pull-request" => {
                parsed.kind = Some(IsKind::PullRequest);
                true
            }
            _ => false,
        },
        "author" => {
            parsed.author = Some(lower);
            true
        }
        "assignee" => {
            parsed.assignee = Some(lower);
            true
        }
        "mentions" => {
            parsed.mentions = Some(lower);
            true
        }
        "label" => {
            parsed.labels.push(lower);
            true
        }
        "milestone" => {
            parsed.milestone = Some(lower);
            true
        }
        "language" | "lang" => {
            parsed.language = Some(lower);
            true
        }
        "path" => {
            parsed.path = Some(value.to_owned());
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qualifiers_are_taken_out_of_the_text() {
        let q = parse("crash on start repo:Alice/Demo is:open author:Bob label:bug").unwrap();
        assert_eq!(q.text, "crash on start");
        assert_eq!(q.repo, Some(("alice".into(), "demo".into())));
        assert_eq!(q.state, Some(IsState::Open));
        assert_eq!(q.author.as_deref(), Some("bob"));
        assert_eq!(q.labels, vec!["bug"]);
    }

    #[test]
    fn quotes_keep_values_and_phrases_together() {
        let q = parse(r#"label:"Good First Issue" "two words" milestone:"v 1.0""#).unwrap();
        assert_eq!(q.labels, vec!["good first issue"]);
        assert_eq!(q.milestone.as_deref(), Some("v 1.0"));
        assert_eq!(q.text, "two words");
    }

    #[test]
    fn unknown_or_empty_qualifiers_stay_text() {
        let q = parse("http://example.com foo:bar is: label: repo:noslash is:bogus").unwrap();
        assert_eq!(
            q.text,
            "http://example.com foo:bar is: label: repo:noslash is:bogus"
        );
        assert!(!q.has_issue_qualifiers());
    }

    #[test]
    fn the_last_state_and_kind_win_and_labels_add_up() {
        let q = parse("is:open is:closed is:issue is:pr label:a label:b").unwrap();
        assert_eq!(q.state, Some(IsState::Closed));
        assert_eq!(q.kind, Some(IsKind::PullRequest));
        assert_eq!(q.labels, vec!["a", "b"]);
    }

    #[test]
    fn long_queries_are_refused() {
        assert!(matches!(
            parse(&"a".repeat(QUERY_MAX_LEN + 1)),
            Err(Error::Invalid { .. })
        ));
        let many = "label:x ".repeat(QUALIFIERS_MAX + 1);
        assert!(matches!(parse(&many), Err(Error::Invalid { .. })));
    }
}
