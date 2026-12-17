//! EditorConfig (E09.16): the properties that apply to a file, from the `.editorconfig` files of its
//! directories at a revision (<https://editorconfig.org>).
//!
//! Sections apply by their glob (`*`, `**`, `?`, `[set]`, `[!set]`, `{a,b}`, `{1..3}`); a glob with a
//! slash is relative to the directory of its file, one without matches the name at any depth. A file that
//! says `root = true` ends the search upwards; files nearer to the file win; `unset` removes a property.
//! Keys and the values of the known keys are lower-case.

use std::collections::BTreeMap;

use super::{ReadFile, read_file};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes as base_codes};
use crate::repos::RepoRef;

/// The properties whose values are lower-cased (the specification's list).
const LOWER_VALUES: &[&str] = &[
    "indent_style",
    "indent_size",
    "tab_width",
    "end_of_line",
    "charset",
    "trim_trailing_whitespace",
    "insert_final_newline",
    "max_line_length",
    "root",
];
/// The longest `.editorconfig` read.
const MAX_BYTES: u64 = 256 * 1024;
/// The most alternatives a brace expression expands to.
const MAX_ALTERNATIVES: usize = 64;

/// One section of an `.editorconfig` file.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Section {
    glob: String,
    properties: Vec<(String, String)>,
}

/// A parsed `.editorconfig` file.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
struct EditorConfigFile {
    root: bool,
    sections: Vec<Section>,
}

fn parse(text: &str) -> EditorConfigFile {
    let mut file = EditorConfigFile::default();
    let mut current: Option<Section> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
            if let Some(done) = current.take() {
                file.sections.push(done);
            }
            current = Some(Section {
                glob: inner.to_owned(),
                properties: Vec::new(),
            });
            continue;
        }
        let Some((key, value)) = line.split_once('=').or_else(|| line.split_once(':')) else {
            continue;
        };
        let key = key.trim().to_lowercase();
        let value = value.trim();
        let value = if LOWER_VALUES.contains(&key.as_str()) {
            value.to_lowercase()
        } else {
            value.to_owned()
        };
        match current.as_mut() {
            Some(section) => section.properties.push((key, value)),
            None if key == "root" => file.root = value == "true",
            None => {}
        }
    }
    if let Some(done) = current.take() {
        file.sections.push(done);
    }
    file
}

/// Expands `{a,b}` and `{1..3}` into alternatives (at most [`MAX_ALTERNATIVES`]); a brace pair with
/// neither is kept literally.
fn expand_braces(glob: &str) -> Vec<String> {
    let chars: Vec<char> = glob.chars().collect();
    let mut depth = 0usize;
    let mut open = None;
    for (i, c) in chars.iter().enumerate() {
        match c {
            '\\' => {}
            '{' => {
                if depth == 0 {
                    open = Some(i);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0
                    && let Some(start) = open
                {
                    let inner: String = chars[start + 1..i].iter().collect();
                    let head: String = chars[..start].iter().collect();
                    let tail: String = chars[i + 1..].iter().collect();
                    let options = split_options(&inner);
                    let alternatives: Vec<String> = match options.as_slice() {
                        [single] => match numeric_range(single) {
                            Some(range) => range,
                            None => {
                                let literal = format!("{head}\\{{{single}\\}}{tail}");
                                return expand_braces(&literal);
                            }
                        },
                        many => many.to_vec(),
                    };
                    let mut out = Vec::new();
                    for alternative in alternatives {
                        for expanded in expand_braces(&format!("{head}{alternative}{tail}")) {
                            out.push(expanded);
                            if out.len() >= MAX_ALTERNATIVES {
                                return out;
                            }
                        }
                    }
                    return out;
                }
            }
            _ => {}
        }
    }
    vec![glob.to_owned()]
}

fn split_options(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for c in inner.chars() {
        match c {
            '{' => {
                depth += 1;
                current.push(c);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                current.push(c);
            }
            ',' if depth == 0 => parts.push(std::mem::take(&mut current)),
            other => current.push(other),
        }
    }
    parts.push(current);
    parts
}

fn numeric_range(text: &str) -> Option<Vec<String>> {
    let (a, b) = text.split_once("..")?;
    let (a, b): (i64, i64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    let (low, high) = (a.min(b), a.max(b));
    if high - low >= MAX_ALTERNATIVES as i64 {
        return None;
    }
    Some((low..=high).map(|n| n.to_string()).collect())
}

fn matches_here(pattern: &[char], text: &[char]) -> bool {
    let Some(first) = pattern.first() else {
        return text.is_empty();
    };
    match first {
        '*' if pattern.get(1) == Some(&'*') => {
            if pattern.get(2) == Some(&'/') {
                let rest = &pattern[3..];
                matches_here(rest, text)
                    || text
                        .iter()
                        .enumerate()
                        .any(|(i, c)| *c == '/' && matches_here(rest, &text[i + 1..]))
            } else {
                let rest = &pattern[2..];
                (0..=text.len()).any(|i| matches_here(rest, &text[i..]))
            }
        }
        '*' => {
            let rest = &pattern[1..];
            for i in 0..=text.len() {
                if matches_here(rest, &text[i..]) {
                    return true;
                }
                if i < text.len() && text[i] == '/' {
                    break;
                }
            }
            false
        }
        '?' => text.first().is_some_and(|c| *c != '/') && matches_here(&pattern[1..], &text[1..]),
        '[' => {
            let Some(end) = pattern.iter().skip(1).position(|c| *c == ']').map(|p| p + 1) else {
                return text.first() == Some(&'[') && matches_here(&pattern[1..], &text[1..]);
            };
            let mut set = &pattern[1..end];
            let negate = set.first() == Some(&'!');
            if negate {
                set = &set[1..];
            }
            let Some(c) = text.first() else {
                return false;
            };
            let mut found = false;
            let mut i = 0;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == '-' {
                    found |= (set[i]..=set[i + 2]).contains(c);
                    i += 3;
                } else {
                    found |= set[i] == *c;
                    i += 1;
                }
            }
            *c != '/' && found != negate && matches_here(&pattern[end + 1..], &text[1..])
        }
        '\\' if pattern.len() > 1 => {
            text.first() == Some(&pattern[1]) && matches_here(&pattern[2..], &text[1..])
        }
        c => text.first() == Some(c) && matches_here(&pattern[1..], &text[1..]),
    }
}

/// Whether the section glob `glob` of an `.editorconfig` in the directory `dir` (empty: the root) applies
/// to `path` (relative to the repository root).
fn section_applies(glob: &str, dir: &str, path: &str) -> bool {
    let relative = if dir.is_empty() {
        path
    } else {
        match path.strip_prefix(dir).and_then(|rest| rest.strip_prefix('/')) {
            Some(rest) => rest,
            None => return false,
        }
    };
    let (glob, subject) = if glob.contains('/') {
        (glob.strip_prefix('/').unwrap_or(glob), relative)
    } else {
        (glob, relative.rsplit('/').next().unwrap_or(relative))
    };
    let subject: Vec<char> = subject.chars().collect();
    expand_braces(glob)
        .iter()
        .any(|alternative| matches_here(&alternative.chars().collect::<Vec<_>>(), &subject))
}

/// The properties `files` (from the root downwards: `(directory, text)`) give to `path`.
fn properties_for(files: &[(String, String)], path: &str) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for (dir, text) in files {
        for section in parse(text).sections {
            if section_applies(&section.glob, dir, path) {
                for (key, value) in section.properties {
                    if value.eq_ignore_ascii_case("unset") {
                        found.remove(&key);
                    } else {
                        found.insert(key, value);
                    }
                }
            }
        }
    }
    // `indent_style = tab` without a size means the size of a tab; `indent_size = tab` uses `tab_width`.
    if found.get("indent_style").map(String::as_str) == Some("tab") && !found.contains_key("indent_size") {
        found.insert("indent_size".to_owned(), "tab".to_owned());
    }
    if found.get("indent_size").map(String::as_str) == Some("tab")
        && let Some(width) = found.get("tab_width").cloned()
    {
        found.insert("indent_size".to_owned(), width);
    }
    if let Some(size) = found.get("indent_size").cloned()
        && size != "tab"
        && !found.contains_key("tab_width")
    {
        found.insert("tab_width".to_owned(), size);
    }
    found
}

/// The EditorConfig properties of a file at a revision, from the `.editorconfig` files of its directories
/// (the nearest `root = true` ends the search). Whoever may read the code.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision` and `path`;
/// `DeadlineExceeded`.
pub async fn get_editorconfig(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    rev: Option<&str>,
    path: &str,
) -> Result<BTreeMap<String, String>, Error> {
    let path = super::path_of(path)?;
    if path.is_empty() {
        return Err(Error::invalid("path", base_codes::REQUIRED));
    }
    let mut directories = vec![String::new()];
    let mut walked = String::new();
    let parts: Vec<&str> = path.split('/').collect();
    for part in &parts[..parts.len() - 1] {
        if !walked.is_empty() {
            walked.push('/');
        }
        walked.push_str(part);
        directories.push(walked.clone());
    }
    // From the nearest directory up until a file says `root = true`.
    let mut found: Vec<(String, String)> = Vec::new();
    for dir in directories.iter().rev() {
        let config = if dir.is_empty() {
            ".editorconfig".to_owned()
        } else {
            format!("{dir}/.editorconfig")
        };
        let read = read_file(
            ctx,
            actor,
            ReadFile {
                repo: repo.clone(),
                rev: rev.map(str::to_owned),
                path: config,
                lines: None,
                max_bytes: Some(MAX_BYTES),
            },
        )
        .await;
        let content = match read {
            Ok(content) => content,
            Err(Error::Invalid { fields }) if fields.iter().any(|f| f.field == "path") => continue,
            Err(other) => return Err(other),
        };
        let Some(text) = content.text else {
            continue;
        };
        let root = parse(&text).root;
        found.push((dir.clone(), text));
        if root {
            break;
        }
    }
    found.reverse();
    Ok(properties_for(&found, &path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(d, t)| ((*d).to_owned(), (*t).to_owned()))
            .collect()
    }

    #[test]
    fn sections_apply_by_glob() {
        let root = "root = true\n[*]\nindent_style = space\nindent_size = 2\n[*.{rs,toml}]\nindent_size = 4\n[docs/**.md]\nindent_size = unset\n";
        let list = files(&[("", root)]);
        let rs = properties_for(&list, "src/main.rs");
        assert_eq!(rs["indent_style"], "space");
        assert_eq!(rs["indent_size"], "4");
        let txt = properties_for(&list, "a/b.txt");
        assert_eq!(txt["indent_size"], "2");
        let md = properties_for(&list, "docs/x/y.md");
        assert!(!md.contains_key("indent_size"));
    }

    #[test]
    fn nearer_files_win_and_tab_sizes_follow() {
        let list = files(&[
            ("", "[*]\nindent_style = tab\n"),
            ("sub", "[*.c]\nindent_style = space\nindent_size = 3\n"),
        ]);
        let top = properties_for(&list, "a.c");
        assert_eq!(top["indent_style"], "tab");
        assert_eq!(top["indent_size"], "tab");
        let sub = properties_for(&list, "sub/a.c");
        assert_eq!(sub["indent_style"], "space");
        assert_eq!(sub["indent_size"], "3");
        assert_eq!(sub["tab_width"], "3");
        assert!(properties_for(&list, "other/sub/a.c").contains_key("indent_size"));
    }

    #[test]
    fn globs_with_a_slash_are_anchored() {
        assert!(section_applies("/src/*.rs", "", "src/a.rs"));
        assert!(!section_applies("/src/*.rs", "", "x/src/a.rs"));
        assert!(section_applies("**/a.rs", "", "a.rs"));
        assert!(section_applies("{1..3}.txt", "", "2.txt"));
        assert!(section_applies("[!a]b", "", "cb"));
        assert!(!section_applies("[!a]b", "", "ab"));
    }
}
