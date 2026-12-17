//! Variable expansion of template repositories, with Gitea's variable names: `$REPO_NAME`,
//! `$TEMPLATE_NAME`, `$REPO_OWNER`, `$TEMPLATE_OWNER`, `$REPO_DESCRIPTION`, `$TEMPLATE_DESCRIPTION`,
//! `$REPO_LINK`, `$TEMPLATE_LINK`, `$REPO_HTTPS_URL`, `$TEMPLATE_HTTPS_URL`, `$REPO_SSH_URL`,
//! `$TEMPLATE_SSH_URL`, each also with a transform suffix `_CAMEL`, `_KEBAB`, `_LOWER`, `_PASCAL`,
//! `_SNAKE`, `_TITLE` or `_UPPER`, and in the braced form `${REPO_NAME}`. Unknown names stay as written.
//! At a position the longest known name wins (`$REPO_NAME_UPPER`, not `$REPO_NAME` followed by `_UPPER`).

/// The variables of one generation, `(NAME, value)`.
pub(super) struct Variables(pub(super) Vec<(&'static str, String)>);

const TRANSFORMS: [&str; 6] = ["CAMEL", "KEBAB", "LOWER", "PASCAL", "SNAKE", "TITLE"];

fn words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut previous_lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            previous_lower = false;
            continue;
        }
        if c.is_uppercase() && previous_lower && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        previous_lower = c.is_lowercase() || c.is_ascii_digit();
        current.push(c);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first
            .to_uppercase()
            .chain(chars.flat_map(char::to_lowercase))
            .collect(),
        None => String::new(),
    }
}

/// Applies a transform (`UPPER` and the six above) to a value.
pub(super) fn transform(kind: &str, value: &str) -> String {
    match kind {
        "UPPER" => value.to_uppercase(),
        "LOWER" => value.to_lowercase(),
        // Every run of letters and digits starts with a capital; the rest of it is lower case.
        "TITLE" => {
            let mut out = String::new();
            let mut start = true;
            for c in value.chars() {
                if c.is_alphanumeric() {
                    if start {
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                    start = false;
                } else {
                    out.push(c);
                    start = true;
                }
            }
            out
        }
        "PASCAL" => words(value).iter().map(|w| capitalize(w)).collect(),
        "CAMEL" => words(value)
            .iter()
            .enumerate()
            .map(|(i, w)| if i == 0 { w.to_lowercase() } else { capitalize(w) })
            .collect(),
        "SNAKE" => words(value)
            .iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("_"),
        "KEBAB" => words(value)
            .iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join("-"),
        _ => value.to_owned(),
    }
}

impl Variables {
    /// Every name with its value, transforms included, longest names first.
    fn table(&self) -> Vec<(String, String)> {
        let mut table = Vec::new();
        for (name, value) in &self.0 {
            table.push(((*name).to_owned(), value.clone()));
            for kind in TRANSFORMS.iter().copied().chain(["UPPER"]) {
                table.push((format!("{name}_{kind}"), transform(kind, value)));
            }
        }
        table.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        table
    }

    /// `text` with every `$NAME` and `${NAME}` of the table replaced.
    pub(super) fn expand(&self, text: &str) -> String {
        expand_with(&self.table(), text)
    }
}

fn expand_with(table: &[(String, String)], text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name_part, braced) = match after.strip_prefix('{') {
            Some(inner) => (inner, true),
            None => (after, false),
        };
        let hit = table.iter().find(|(name, _)| {
            name_part.starts_with(name.as_str())
                && (!braced || name_part[name.len()..].starts_with('}'))
                && (braced
                    || !name_part[name.len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_uppercase() || c == '_'))
        });
        match hit {
            Some((name, value)) => {
                out.push_str(value);
                let consumed = 1 + usize::from(braced) * 2 + name.len();
                rest = &rest[i + consumed..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The lines of a `.gitea/template` file: patterns, without blank lines and `#` comments.
pub(super) fn patterns(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// Glob match of a path: `*` any run without `/`, `**` any run, `?` one character except `/`.
pub(super) fn glob_match(pattern: &str, path: &str) -> bool {
    fn go(p: &[char], s: &[char]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some('*') if p.get(1) == Some(&'*') => {
                let mut rest = &p[2..];
                while rest.first() == Some(&'*') {
                    rest = &rest[1..];
                }
                (0..=s.len()).any(|k| go(rest, &s[k..]))
            }
            Some('*') => {
                let limit = s.iter().position(|c| *c == '/').unwrap_or(s.len());
                (0..=limit).any(|k| go(&p[1..], &s[k..]))
            }
            Some('?') => s.first().is_some_and(|c| *c != '/') && go(&p[1..], &s[1..]),
            Some(c) => s.first() == Some(c) && go(&p[1..], &s[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = path.chars().collect();
    go(&p, &s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Variables {
        Variables(vec![
            ("REPO_NAME", "my-cool_repo".into()),
            ("TEMPLATE_NAME", "Base Template".into()),
            ("REPO_OWNER", "alice".into()),
        ])
    }

    #[test]
    fn gitea_variable_names_and_transforms_expand() {
        let v = vars();
        assert_eq!(v.expand("$REPO_NAME"), "my-cool_repo");
        assert_eq!(v.expand("${REPO_NAME}!"), "my-cool_repo!");
        assert_eq!(v.expand("$REPO_NAME_UPPER"), "MY-COOL_REPO");
        assert_eq!(v.expand("$REPO_NAME_LOWER"), "my-cool_repo");
        assert_eq!(v.expand("$REPO_NAME_CAMEL"), "myCoolRepo");
        assert_eq!(v.expand("$REPO_NAME_PASCAL"), "MyCoolRepo");
        assert_eq!(v.expand("$REPO_NAME_SNAKE"), "my_cool_repo");
        assert_eq!(v.expand("$REPO_NAME_KEBAB"), "my-cool-repo");
        assert_eq!(v.expand("$REPO_NAME_TITLE"), "My-Cool_Repo");
        assert_eq!(
            v.expand("$TEMPLATE_NAME_SNAKE by $REPO_OWNER"),
            "base_template by alice"
        );
    }

    #[test]
    fn unknown_names_and_longer_identifiers_stay_as_written() {
        let v = vars();
        assert_eq!(v.expand("$UNKNOWN and $ and $5"), "$UNKNOWN and $ and $5");
        assert_eq!(v.expand("$REPO_NAMES"), "$REPO_NAMES");
        assert_eq!(v.expand("cost: $REPO_OWNER$"), "cost: alice$");
        assert_eq!(v.expand("${REPO_NAME"), "${REPO_NAME");
    }

    #[test]
    fn globs_follow_the_path_separator() {
        assert!(glob_match("*.txt", "a.txt"));
        assert!(!glob_match("*.txt", "dir/a.txt"));
        assert!(glob_match("**.txt", "dir/sub/a.txt"));
        assert!(glob_match("src/**", "src/a/b.rs"));
        assert!(glob_match("README.m?", "README.md"));
        assert!(!glob_match("README.m?", "README.m/"));
        assert_eq!(patterns("# note\n\n*.md \n  src/**\n"), ["*.md", "src/**"]);
    }
}
