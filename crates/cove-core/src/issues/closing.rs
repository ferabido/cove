//! Finding what a commit message says about issues (E10.8): `fixes #12`, `reopens owner/repo#3`, or a bare
//! `#12`. Pure functions; the effects are in `commit_refs.rs`.
//!
//! Ported in spirit from Gitea (MIT), `modules/references` and its default `[repository] CLOSE_KEYWORDS` /
//! `REOPEN_KEYWORDS` (see THIRD-PARTY-NOTICES.md), written from the documented behaviour:
//!
//! - **Close keywords:** `close`, `closes`, `closed`, `fix`, `fixes`, `fixed`, `resolve`, `resolves`,
//!   `resolved`. **Reopen keywords:** `reopen`, `reopens`, `reopened`. Case does not matter.
//! - A keyword applies to the reference that follows it: the keyword as a whole word (a word boundary before
//!   it: start of text, white space or punctuation, but not a letter, digit, `_`, `-`, `/`, `.`, `&`, `#`),
//!   an optional `:`, white space, then `#12` or `owner/repo#12` (what [`parse_references`] accepts; the
//!   same rules for the characters around a reference). Each reference has its own keyword: `fixes #1, #2`
//!   closes #1 and only mentions #2.
//! - Code is **not** skipped: a commit message is plain text, and an indented line is not code there.
//! - A reference without a keyword is a plain mention. Per target the **last** keyword in the message wins.
//!
//! [`parse_references`]: super::refs::parse_references

use super::refs::{MAX_REFERENCES, RawReference, scan_references};

/// What a keyword asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeywordAction {
    /// `close`, `fix`, `resolve` and their forms.
    Close,
    /// `reopen` and its forms.
    Reopen,
}

/// One issue a commit message names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitMention {
    /// `owner/repo` of the long form; `None`: the repository of the commit.
    pub repo: Option<(String, String)>,
    /// The number.
    pub number: i64,
    /// The keyword in front of it; `None`: a plain mention.
    pub action: Option<KeywordAction>,
}

fn keyword(word: &str) -> Option<KeywordAction> {
    match word.to_ascii_lowercase().as_str() {
        "close" | "closes" | "closed" | "fix" | "fixes" | "fixed" | "resolve" | "resolves" | "resolved" => {
            Some(KeywordAction::Close)
        }
        "reopen" | "reopens" | "reopened" => Some(KeywordAction::Reopen),
        _ => None,
    }
}

/// The keyword right before the reference that begins at `begin`.
fn keyword_before(chars: &[char], begin: usize) -> Option<KeywordAction> {
    let mut at = begin;
    while at > 0 && chars[at - 1].is_whitespace() {
        at -= 1;
    }
    if at == begin {
        return None;
    }
    if at > 0 && chars[at - 1] == ':' {
        at -= 1;
    }
    let end = at;
    while at > 0 && chars[at - 1].is_ascii_alphabetic() {
        at -= 1;
    }
    if at == end || (at > 0 && !boundary_before(chars[at - 1])) {
        return None;
    }
    keyword(&chars[at..end].iter().collect::<String>())
}

fn boundary_before(c: char) -> bool {
    !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '&' | '#'))
}

/// The issues `message` names, each once in the order of its first appearance, with the keyword in front of
/// its last keyword occurrence; at most 50.
pub fn parse_commit_message(message: &str) -> Vec<CommitMention> {
    let chars: Vec<char> = message.chars().collect();
    let mut found: Vec<CommitMention> = Vec::new();
    for (begin, RawReference { repo, number }) in scan_references(&chars) {
        let action = keyword_before(&chars, begin);
        if let Some(known) = found.iter_mut().find(|m| m.repo == repo && m.number == number) {
            if action.is_some() {
                known.action = action;
            }
        } else if found.len() < MAX_REFERENCES {
            found.push(CommitMention { repo, number, action });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(message: &str) -> (i64, Option<KeywordAction>) {
        let found = parse_commit_message(message);
        assert_eq!(found.len(), 1, "{message}: {found:?}");
        (found[0].number, found[0].action)
    }

    #[test]
    fn every_close_keyword_in_any_case() {
        for word in [
            "close", "closes", "closed", "fix", "fixes", "fixed", "resolve", "resolves", "resolved",
        ] {
            for text in [
                format!("{word} #4"),
                format!("{} #4", word.to_uppercase()),
                format!("{}{} #4", word[..1].to_uppercase(), &word[1..]),
                format!("{word}: #4"),
                format!("Subject\n\nbody text.\n{word}   #4\n"),
                format!("({word} #4)"),
            ] {
                assert_eq!(one(&text), (4, Some(KeywordAction::Close)), "{text}");
            }
        }
    }

    #[test]
    fn every_reopen_keyword() {
        for word in ["reopen", "reopens", "reopened", "Reopens"] {
            assert_eq!(
                one(&format!("{word} #9")),
                (9, Some(KeywordAction::Reopen)),
                "{word}"
            );
        }
    }

    #[test]
    fn cross_repository_form() {
        let found = parse_commit_message("Fixes acme/web#12 and see other/lib#3");
        assert_eq!(
            found,
            vec![
                CommitMention {
                    repo: Some(("acme".into(), "web".into())),
                    number: 12,
                    action: Some(KeywordAction::Close)
                },
                CommitMention {
                    repo: Some(("other".into(), "lib".into())),
                    number: 3,
                    action: None
                },
            ]
        );
    }

    #[test]
    fn a_keyword_applies_to_the_next_reference_only() {
        let found = parse_commit_message("fixes #1, #2");
        assert_eq!(found[0].action, Some(KeywordAction::Close));
        assert_eq!(found[1].action, None);
        let found = parse_commit_message("fixes #1, closes #2");
        assert!(found.iter().all(|m| m.action == Some(KeywordAction::Close)));
    }

    #[test]
    fn plain_mentions_and_non_keywords() {
        assert_eq!(one("see #5"), (5, None));
        assert_eq!(one("prefixes #5"), (5, None));
        assert_eq!(one("pre-fix #5"), (5, None));
        assert_eq!(parse_commit_message("fixes#5"), vec![]);
        assert_eq!(one("fixes\n#5"), (5, Some(KeywordAction::Close)));
        assert_eq!(one("unfixes #5"), (5, None));
        assert_eq!(parse_commit_message("fixes things"), vec![]);
        assert_eq!(parse_commit_message("fixes abc#5"), vec![]);
    }

    #[test]
    fn last_keyword_wins_and_order_is_first_appearance() {
        let found = parse_commit_message("#7 first, fixes #8, see #7, reopens #7");
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].number, found[0].action),
            (7, Some(KeywordAction::Reopen))
        );
        assert_eq!(
            (found[1].number, found[1].action),
            (8, Some(KeywordAction::Close))
        );
    }

    #[test]
    fn code_is_not_skipped_in_commit_messages() {
        assert_eq!(one("Subject\n\n    fixes #3"), (3, Some(KeywordAction::Close)));
    }
}
