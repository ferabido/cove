//! Finding references in user text: `#123` (an issue or pull request of the same repository) and
//! `owner/repo#123` (of another one). Pure functions, shared by everything that reads the markup of issue
//! text (references here, mentions of users elsewhere): [`strip_code`] removes what must never be
//! interpreted.
//!
//! Rules (after Gitea's `modules/references`, written from its documented behaviour):
//!
//! - Fenced code blocks (lines of at least three backticks or tildes, up to the closing fence of the same
//!   character or the end of the text), indented code blocks (four spaces or a tab) and inline code spans
//!   (a run of backticks up to the next run of the same length) are ignored.
//! - A reference is `#` and one to nine digits, not followed by a letter, digit or `_`; the character
//!   before it (or before the `owner/repo` of the long form) is not a letter, digit, `_`, `-`, `.`, `/`,
//!   `&` or `#`. So `abc#1`, `&#123;`, `a/b/c#1` and `https://host/o/r#1` are no references.
//! - `owner/repo` are made of letters, digits, `-`, `_` and `.`.
//! - Number 0 is no reference. Each distinct reference is returned once, in the order of its first
//!   appearance.

/// The most references one text can make; the rest is ignored.
pub const MAX_REFERENCES: usize = 50;

/// The most occurrences [`scan_references`] reports.
const SCAN_LIMIT: usize = 500;

/// A reference as written.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RawReference {
    /// `owner/repo` of the long form; `None`: the repository of the text.
    pub repo: Option<(String, String)>,
    /// The number.
    pub number: i64,
}

/// `text` without code: fenced and indented code blocks and inline code spans are replaced by spaces (line
/// breaks stay), everything else is unchanged.
pub fn strip_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let trimmed = content.trim_start_matches(' ');
        let indent = content.len() - trimmed.len();
        let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = marker.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        match fence {
            Some((open, len)) => {
                if marker == Some(open) && run >= len && trimmed[run..].trim().is_empty() {
                    fence = None;
                }
                blank(&mut out, line);
            }
            None if indent < 4 && run >= 3 && !(marker == Some('`') && trimmed[run..].contains('`')) => {
                fence = marker.map(|m| (m, run));
                blank(&mut out, line);
            }
            None if indent >= 4 || content.starts_with('\t') => blank(&mut out, line),
            None => out.push_str(&strip_spans(line)),
        }
    }
    out
}

/// Spaces for the characters of `line`, keeping its line break.
fn blank(out: &mut String, line: &str) {
    for c in line.chars() {
        out.push(if c == '\n' || c == '\r' { c } else { ' ' });
    }
}

/// `line` without inline code spans.
fn strip_spans(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '`' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i] == '`' {
            i += 1;
        }
        let len = i - start;
        // The next run of exactly the same length closes the span.
        let mut j = i;
        let mut close = None;
        while j < chars.len() {
            if chars[j] == '`' {
                let run_start = j;
                while j < chars.len() && chars[j] == '`' {
                    j += 1;
                }
                if j - run_start == len {
                    close = Some(j);
                    break;
                }
            } else {
                j += 1;
            }
        }
        match close {
            Some(end) => {
                out.extend(std::iter::repeat_n(' ', end - start));
                i = end;
            }
            // No closing run: the backticks are plain text.
            None => out.extend(std::iter::repeat_n('`', len)),
        }
    }
    out
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

/// Whether a reference may start after `c`.
fn may_follow(c: char) -> bool {
    !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '&' | '#'))
}

/// The references in `text`, code excluded; at most [`MAX_REFERENCES`].
pub fn parse_references(text: &str) -> Vec<RawReference> {
    let chars: Vec<char> = strip_code(text).chars().collect();
    let mut distinct: Vec<RawReference> = Vec::new();
    for (_, reference) in scan_references(&chars) {
        if !distinct.contains(&reference) {
            distinct.push(reference);
            if distinct.len() == MAX_REFERENCES {
                break;
            }
        }
    }
    distinct
}

/// Every occurrence of a reference in `chars` with the index where it begins (the `owner` of the long
/// form, or the `#`); at most [`SCAN_LIMIT`] occurrences. Code is not looked at here: callers strip it
/// when it matters (commit messages are scanned as they are).
pub(super) fn scan_references(chars: &[char]) -> Vec<(usize, RawReference)> {
    let mut found: Vec<(usize, RawReference)> = Vec::new();
    for (at, c) in chars.iter().enumerate() {
        if *c != '#' {
            continue;
        }
        let digits = chars[at + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        let after = chars.get(at + 1 + digits);
        if digits == 0 || digits > 9 || after.is_some_and(|c| c.is_alphanumeric() || *c == '_') {
            continue;
        }
        let number: i64 = chars[at + 1..at + 1 + digits]
            .iter()
            .collect::<String>()
            .parse()
            .unwrap_or(0);
        if number == 0 {
            continue;
        }
        // The long form: `owner/repo` right before the `#`.
        let mut start = at;
        while start > 0 && is_name_char(chars[start - 1]) {
            start -= 1;
        }
        let name: String = chars[start..at].iter().collect();
        let (repo, begin) = if start > 0 && chars[start - 1] == '/' && !name.is_empty() {
            let mut owner_start = start - 1;
            while owner_start > 0 && is_name_char(chars[owner_start - 1]) {
                owner_start -= 1;
            }
            let owner: String = chars[owner_start..start - 1].iter().collect();
            if owner.is_empty() {
                continue;
            }
            (Some((owner, name)), owner_start)
        } else if name.is_empty() {
            (None, at)
        } else {
            continue;
        };
        if begin > 0 && !may_follow(chars[begin - 1]) {
            continue;
        }
        let reference = RawReference { repo, number };
        found.push((begin, reference));
        if found.len() == SCAN_LIMIT {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn short(numbers: &[i64]) -> Vec<RawReference> {
        numbers
            .iter()
            .map(|n| RawReference {
                repo: None,
                number: *n,
            })
            .collect()
    }

    #[test]
    fn finds_short_and_long_references_once_in_order() {
        assert_eq!(parse_references("see #2, (#1) and #2 again"), short(&[2, 1]));
        assert_eq!(
            parse_references("fixes Acme/web-app#17.\n#3"),
            vec![
                RawReference {
                    repo: Some(("Acme".into(), "web-app".into())),
                    number: 17
                },
                short(&[3])[0].clone()
            ]
        );
        assert_eq!(parse_references("#007"), short(&[7]));
    }

    #[test]
    fn ignores_what_is_no_reference() {
        for text in [
            "abc#1",
            "&#123;",
            "#0",
            "#",
            "#x",
            "#12abc",
            "#12_",
            "a/b/c#1",
            "https://host/o/r#1",
            "x-#1",
            "#1234567890",
            "/r#1",
        ] {
            assert_eq!(parse_references(text), vec![], "{text}");
        }
    }

    #[test]
    fn ignores_code() {
        let text = "`#1` and ``a ` #2`` and\n```\n#3\n```\n    #4\n\t#5\n~~~rust\n#6\n~~~\n#7 `#8";
        assert_eq!(parse_references(text), short(&[7, 8]));
        // An unclosed fence runs to the end; an unclosed backtick is text.
        assert_eq!(parse_references("#1\n```\n#2"), short(&[1]));
        assert_eq!(parse_references("a ` #9"), short(&[9]));
    }

    #[test]
    fn strip_code_keeps_everything_else() {
        assert_eq!(strip_code("a `b` c\n```\nx\n```\nd"), "a     c\n   \n \n   \nd");
        assert_eq!(strip_code("plain #1"), "plain #1");
    }

    #[test]
    fn caps_the_number_of_references() {
        let text: String = (1..=80).map(|n| format!("#{n} ")).collect();
        assert_eq!(parse_references(&text).len(), MAX_REFERENCES);
    }
}
