//! The `on:` of a workflow: which events start it, and the branch, tag and path filters of `push` and
//! `pull_request`.
//!
//! The filter patterns are GitHub's: `*` any characters but `/`, `**` any characters, `?` zero or one of
//! the character before it, `+` one or more of it, `[a-z]` a class, and `!` at the start of a pattern
//! takes matches of the earlier patterns back (the last pattern that matches decides).

use super::node::{Node, WorkflowError};

/// One event of `on:` with its configuration.
#[derive(Clone, Debug, PartialEq)]
pub struct EventTrigger {
    /// The event name (`push`, `pull_request`, `workflow_dispatch`, `schedule` ...).
    pub name: String,
    /// What is configured for it (`null` when nothing).
    pub config: Node,
}

/// Reads the `on:` value: a name, a list of names or a mapping of names to configurations.
///
/// Errors: `on` is missing or of another shape.
pub fn parse_on(on: Option<&Node>) -> Result<Vec<EventTrigger>, WorkflowError> {
    let Some(on) = on else {
        return Err(WorkflowError::new("the workflow has no `on`"));
    };
    match on {
        Node::Str(name) => Ok(vec![EventTrigger {
            name: name.clone(),
            config: Node::Null,
        }]),
        Node::Seq(items) => items
            .iter()
            .map(|item| match item {
                Node::Str(name) => Ok(EventTrigger {
                    name: name.clone(),
                    config: Node::Null,
                }),
                _ => Err(WorkflowError::new("`on` lists something that is no event name")),
            })
            .collect(),
        Node::Map(entries) => Ok(entries
            .iter()
            .map(|(name, config)| EventTrigger {
                name: name.clone(),
                config: config.clone(),
            })
            .collect()),
        _ => Err(WorkflowError::new("`on` is neither a name, a list nor a mapping")),
    }
}

/// A push, as the filters see it.
#[derive(Clone, Copy, Debug)]
pub struct PushEvent<'a> {
    /// The full reference (`refs/heads/main`, `refs/tags/v1`).
    pub git_ref: &'a str,
    /// The files the push changed; `None` when unknown (every path filter then lets it through).
    pub changed: Option<&'a [String]>,
}

/// A pull request event, as the filters see it.
#[derive(Clone, Copy, Debug)]
pub struct PullRequestEvent<'a> {
    /// The activity (`opened`, `synchronize`, `reopened` ...).
    pub action: &'a str,
    /// The branch the pull request merges into (short name).
    pub base_branch: &'a str,
    /// The files the pull request changes; `None` when unknown.
    pub changed: Option<&'a [String]>,
}

/// The activities a `pull_request` trigger reacts to when `types` is not given.
pub const DEFAULT_PULL_REQUEST_TYPES: [&str; 3] = ["opened", "synchronize", "reopened"];

impl EventTrigger {
    fn filter(&self, key: &str) -> Option<Vec<String>> {
        self.config.get(key).map(Node::string_list)
    }

    /// Whether this trigger (named `push`) fires for `event`.
    pub fn matches_push(&self, event: PushEvent<'_>) -> bool {
        if self.name != "push" {
            return false;
        }
        let (kind, short) = if let Some(branch) = event.git_ref.strip_prefix("refs/heads/") {
            (RefKind::Branch, branch)
        } else if let Some(tag) = event.git_ref.strip_prefix("refs/tags/") {
            (RefKind::Tag, tag)
        } else {
            return false;
        };
        let (own, own_ignore, other, other_ignore) = match kind {
            RefKind::Branch => ("branches", "branches-ignore", "tags", "tags-ignore"),
            RefKind::Tag => ("tags", "tags-ignore", "branches", "branches-ignore"),
        };
        let has = |key: &str| self.config.get(key).is_some();
        if let Some(patterns) = self.filter(own)
            && !pattern_list_matches(&patterns, short)
        {
            return false;
        }
        if let Some(patterns) = self.filter(own_ignore)
            && patterns.iter().any(|p| pattern_matches(p, short))
        {
            return false;
        }
        // Only the other kind of reference is filtered: this kind never fires.
        if !has(own) && !has(own_ignore) && (has(other) || has(other_ignore)) {
            return false;
        }
        // Path filters apply to branches; a tag push is not narrowed by them.
        kind == RefKind::Tag || self.paths_match(event.changed)
    }

    /// Whether this trigger (named `pull_request`) fires for `event`.
    pub fn matches_pull_request(&self, event: PullRequestEvent<'_>) -> bool {
        if self.name != "pull_request" {
            return false;
        }
        let types = self.filter("types");
        let type_ok = match &types {
            Some(types) => types.iter().any(|t| t == event.action),
            None => DEFAULT_PULL_REQUEST_TYPES.contains(&event.action),
        };
        if !type_ok {
            return false;
        }
        if let Some(patterns) = self.filter("branches")
            && !pattern_list_matches(&patterns, event.base_branch)
        {
            return false;
        }
        if let Some(patterns) = self.filter("branches-ignore")
            && patterns.iter().any(|p| pattern_matches(p, event.base_branch))
        {
            return false;
        }
        self.paths_match(event.changed)
    }

    /// Whether this trigger (named `name`) fires for an activity of an event that has `types` and no
    /// other filter: `issues`, `issue_comment`, `release`, `pull_request_review`, `fork`, `create`,
    /// `delete`. Without `types` every activity fires.
    pub fn matches_activity(&self, name: &str, action: &str) -> bool {
        if self.name != name {
            return false;
        }
        match self.filter("types") {
            Some(types) => types.iter().any(|t| t == action),
            None => true,
        }
    }

    /// The cron entries of a `schedule` trigger.
    pub fn cron_entries(&self) -> Vec<String> {
        if self.name != "schedule" {
            return Vec::new();
        }
        match &self.config {
            Node::Seq(items) => items
                .iter()
                .filter_map(|item| item.get("cron").and_then(Node::scalar))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The `inputs` of a `workflow_dispatch` trigger, with `given` applied: defaults for the missing ones,
    /// booleans and numbers typed. Returns the context value (strings stay strings).
    ///
    /// Errors: the name of the input and the code (`required`, `unknown`, `invalid`, `invalid_choice`).
    pub fn resolve_inputs(
        &self,
        given: &std::collections::BTreeMap<String, String>,
    ) -> Result<serde_json::Value, (String, &'static str)> {
        use serde_json::Value;
        let mut out = serde_json::Map::new();
        let declared: Vec<(String, Node)> = self
            .config
            .get("inputs")
            .and_then(Node::as_map)
            .map(<[_]>::to_vec)
            .unwrap_or_default();
        for name in given.keys() {
            if !declared.iter().any(|(n, _)| n == name) {
                return Err((name.clone(), "unknown"));
            }
        }
        for (name, spec) in &declared {
            let kind = spec
                .get("type")
                .and_then(Node::scalar)
                .unwrap_or_else(|| "string".to_owned());
            let supplied = given
                .get(name)
                .cloned()
                .or_else(|| spec.get("default").and_then(Node::scalar));
            let required = matches!(spec.get("required"), Some(Node::Bool(true)));
            let value = match supplied {
                Some(text) => text,
                None if required => return Err((name.clone(), "required")),
                None if kind == "boolean" => "false".to_owned(),
                None => String::new(),
            };
            let typed = match kind.as_str() {
                "boolean" => match value.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    _ => return Err((name.clone(), "invalid")),
                },
                "number" => value
                    .parse::<f64>()
                    .ok()
                    .and_then(serde_json::Number::from_f64)
                    .map(Value::Number)
                    .or_else(|| value.is_empty().then_some(Value::Null))
                    .ok_or((name.clone(), "invalid"))?,
                "choice" => {
                    let options = spec.get("options").map(Node::string_list).unwrap_or_default();
                    if !value.is_empty() && !options.contains(&value) {
                        return Err((name.clone(), "invalid_choice"));
                    }
                    Value::String(value)
                }
                _ => Value::String(value),
            };
            out.insert(name.clone(), typed);
        }
        Ok(Value::Object(out))
    }

    fn paths_match(&self, changed: Option<&[String]>) -> bool {
        let Some(changed) = changed else {
            return true;
        };
        if let Some(patterns) = self.filter("paths")
            && !changed.iter().any(|path| pattern_list_matches(&patterns, path))
        {
            return false;
        }
        if let Some(patterns) = self.filter("paths-ignore")
            && !changed.is_empty()
            && changed
                .iter()
                .all(|path| patterns.iter().any(|p| pattern_matches(p, path)))
        {
            return false;
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Branch,
    Tag,
}

/// Whether `text` matches the list of patterns: the last pattern that matches decides, `!` takes a match
/// back. A list of only negative patterns matches nothing.
pub fn pattern_list_matches(patterns: &[String], text: &str) -> bool {
    let mut matched = false;
    for pattern in patterns {
        if let Some(negated) = pattern.strip_prefix('!') {
            if pattern_matches(negated, text) {
                matched = false;
            }
        } else if pattern_matches(pattern, text) {
            matched = true;
        }
    }
    matched
}

#[derive(Clone, Debug)]
enum Atom {
    Lit(char),
    Class(Vec<(char, char)>, bool),
    /// `*`
    Star,
    /// `**`
    DoubleStar,
}

#[derive(Clone, Debug)]
struct Piece {
    atom: Atom,
    min: usize,
    max: usize,
}

fn compile(pattern: &str) -> Vec<Piece> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                while chars.get(i) == Some(&'*') {
                    i += 1;
                }
                pieces.push(Piece {
                    atom: Atom::DoubleStar,
                    min: 0,
                    max: usize::MAX,
                });
                continue;
            }
            '*' => pieces.push(Piece {
                atom: Atom::Star,
                min: 0,
                max: usize::MAX,
            }),
            '?' | '+' if !pieces.is_empty() => {
                let last = pieces.last_mut().expect("checked");
                if matches!(last.atom, Atom::Lit(_) | Atom::Class(..)) && (last.min, last.max) == (1, 1) {
                    if chars[i] == '?' {
                        last.min = 0;
                    } else {
                        last.max = usize::MAX;
                    }
                } else {
                    pieces.push(Piece {
                        atom: Atom::Lit(chars[i]),
                        min: 1,
                        max: 1,
                    });
                }
            }
            '[' => {
                let mut j = i + 1;
                let negated = chars.get(j) == Some(&'!');
                if negated {
                    j += 1;
                }
                let mut ranges = Vec::new();
                let mut closed = false;
                while j < chars.len() {
                    if chars[j] == ']' && !ranges.is_empty() {
                        closed = true;
                        break;
                    }
                    if chars.get(j + 1) == Some(&'-') && chars.get(j + 2).is_some_and(|c| *c != ']') {
                        ranges.push((chars[j], chars[j + 2]));
                        j += 3;
                    } else {
                        ranges.push((chars[j], chars[j]));
                        j += 1;
                    }
                }
                if closed {
                    pieces.push(Piece {
                        atom: Atom::Class(ranges, negated),
                        min: 1,
                        max: 1,
                    });
                    i = j + 1;
                    continue;
                }
                pieces.push(Piece {
                    atom: Atom::Lit('['),
                    min: 1,
                    max: 1,
                });
            }
            '\\' if i + 1 < chars.len() => {
                i += 1;
                pieces.push(Piece {
                    atom: Atom::Lit(chars[i]),
                    min: 1,
                    max: 1,
                });
            }
            c => pieces.push(Piece {
                atom: Atom::Lit(c),
                min: 1,
                max: 1,
            }),
        }
        i += 1;
    }
    pieces
}

fn atom_takes(atom: &Atom, c: char) -> bool {
    match atom {
        Atom::Lit(l) => *l == c,
        Atom::Class(ranges, negated) => ranges.iter().any(|(a, b)| *a <= c && c <= *b) != *negated,
        Atom::Star => c != '/',
        Atom::DoubleStar => true,
    }
}

fn run(pieces: &[Piece], text: &[char]) -> bool {
    let Some((piece, rest)) = pieces.split_first() else {
        return text.is_empty();
    };
    let mut taken = 0;
    loop {
        if taken >= piece.min && run(rest, &text[taken..]) {
            return true;
        }
        if taken < piece.max && taken < text.len() && atom_takes(&piece.atom, text[taken]) {
            taken += 1;
        } else {
            return false;
        }
    }
}

/// Whether `text` matches the single `pattern`.
pub fn pattern_matches(pattern: &str, text: &str) -> bool {
    let text: Vec<char> = text.chars().collect();
    run(&compile(pattern), &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(yaml: &str) -> Vec<EventTrigger> {
        let node = Node::parse(yaml).unwrap();
        parse_on(node.get("on")).unwrap()
    }

    fn push(t: &EventTrigger, git_ref: &str, changed: Option<&[&str]>) -> bool {
        let changed: Option<Vec<String>> = changed.map(|c| c.iter().map(|s| (*s).to_owned()).collect());
        t.matches_push(PushEvent {
            git_ref,
            changed: changed.as_deref(),
        })
    }

    #[test]
    fn patterns_follow_github() {
        for (pattern, text, expected) in [
            ("main", "main", true),
            ("main", "main2", false),
            ("releases/*", "releases/v1", true),
            ("releases/*", "releases/v1/x", false),
            ("releases/**", "releases/v1/x", true),
            ("**", "a/b/c", true),
            ("*.md", "README.md", true),
            ("*.md", "docs/README.md", false),
            ("**/*.md", "docs/a/README.md", true),
            ("v[12].*", "v1.4", true),
            ("v[12].*", "v3.4", false),
            ("v[0-9]+", "v123", true),
            ("v[0-9]+", "v", false),
            ("colou?r", "color", true),
            ("colou?r", "colour", true),
            ("colou?r", "colouur", false),
            ("a+b", "aaab", true),
            ("docs/**", "docs/x/y.md", true),
            ("docs/**", "doc/x", false),
        ] {
            assert_eq!(pattern_matches(pattern, text), expected, "{pattern} vs {text}");
        }
        let list = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(pattern_list_matches(
            &list(&["releases/**", "!releases/**-alpha"]),
            "releases/v1"
        ));
        assert!(!pattern_list_matches(
            &list(&["releases/**", "!releases/**-alpha"]),
            "releases/v1-alpha"
        ));
        assert!(
            pattern_list_matches(&list(&["!x", "x"]), "x"),
            "the last match decides"
        );
        assert!(
            !pattern_list_matches(&list(&["!x"]), "y"),
            "only negations match nothing"
        );
    }

    #[test]
    fn the_shapes_of_on() {
        assert_eq!(trigger("on: push")[0].name, "push");
        let list = trigger("on: [push, pull_request]");
        assert_eq!(
            list.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["push", "pull_request"]
        );
        let map = trigger(
            "on:\n  push:\n    branches: [main]\n  pull_request:\n  schedule:\n    - cron: '0 3 * * *'\n",
        );
        assert_eq!(map.len(), 3);
        assert!(map[1].config.is_null());
        assert!(parse_on(None).is_err());
        assert!(parse_on(Some(&Node::Int(1))).is_err());
        assert!(parse_on(Some(&Node::Seq(vec![Node::Int(1)]))).is_err());
    }

    #[test]
    fn push_filters() {
        let any = &trigger("on: push")[0];
        assert!(push(any, "refs/heads/x", None));
        assert!(push(any, "refs/tags/v1", None));
        assert!(!push(any, "refs/pull/1/head", None));

        let branches = &trigger("on:\n  push:\n    branches: [main, 'release/**']\n")[0];
        assert!(push(branches, "refs/heads/main", None));
        assert!(push(branches, "refs/heads/release/1.0", None));
        assert!(!push(branches, "refs/heads/dev", None));
        assert!(
            !push(branches, "refs/tags/main", None),
            "a branch filter alone leaves out tags"
        );

        let ignore = &trigger("on:\n  push:\n    branches-ignore: ['wip/**']\n")[0];
        assert!(push(ignore, "refs/heads/main", None));
        assert!(!push(ignore, "refs/heads/wip/x", None));

        let tags = &trigger("on:\n  push:\n    tags: ['v*']\n")[0];
        assert!(push(tags, "refs/tags/v1", None));
        assert!(!push(tags, "refs/tags/x1", None));
        assert!(
            !push(tags, "refs/heads/v1", None),
            "a tag filter alone leaves out branches"
        );

        let both = &trigger("on:\n  push:\n    branches: [main]\n    tags: ['v*']\n")[0];
        assert!(push(both, "refs/heads/main", None));
        assert!(push(both, "refs/tags/v2", None));
        assert!(!push(both, "refs/heads/dev", None));
    }

    #[test]
    fn path_filters() {
        let paths = &trigger("on:\n  push:\n    paths: ['src/**', '!src/gen/**']\n")[0];
        assert!(push(paths, "refs/heads/main", Some(&["src/a.rs"])));
        assert!(!push(paths, "refs/heads/main", Some(&["src/gen/a.rs"])));
        assert!(!push(paths, "refs/heads/main", Some(&["docs/a.md"])));
        assert!(
            push(paths, "refs/heads/main", Some(&["docs/a.md", "src/a.rs"])),
            "one match is enough"
        );
        assert!(
            push(paths, "refs/heads/main", None),
            "unknown paths do not narrow"
        );
        assert!(
            push(paths, "refs/tags/v1", Some(&["docs/a.md"])),
            "tags ignore path filters"
        );

        let ignore = &trigger("on:\n  push:\n    paths-ignore: ['docs/**', '*.md']\n")[0];
        assert!(!push(
            ignore,
            "refs/heads/main",
            Some(&["docs/a.md", "README.md"])
        ));
        assert!(push(ignore, "refs/heads/main", Some(&["docs/a.md", "src/a.rs"])));
    }

    #[test]
    fn pull_request_filters() {
        let on = |t: &EventTrigger, action: &str, base: &str, changed: Option<&[&str]>| {
            let changed: Option<Vec<String>> = changed.map(|c| c.iter().map(|s| (*s).to_owned()).collect());
            t.matches_pull_request(PullRequestEvent {
                action,
                base_branch: base,
                changed: changed.as_deref(),
            })
        };
        let plain = &trigger("on: pull_request")[0];
        assert!(on(plain, "opened", "main", None));
        assert!(on(plain, "synchronize", "main", None));
        assert!(on(plain, "reopened", "main", None));
        assert!(!on(plain, "closed", "main", None));
        assert!(!on(plain, "labeled", "main", None));

        let typed = &trigger("on:\n  pull_request:\n    types: [closed, labeled]\n    branches: [main]\n")[0];
        assert!(on(typed, "closed", "main", None));
        assert!(!on(typed, "opened", "main", None));
        assert!(!on(typed, "closed", "dev", None));

        let paths = &trigger("on:\n  pull_request:\n    paths: ['src/**']\n")[0];
        assert!(on(paths, "opened", "main", Some(&["src/x"])));
        assert!(!on(paths, "opened", "main", Some(&["docs/x"])));
        assert!(!plain.matches_push(PushEvent {
            git_ref: "refs/heads/x",
            changed: None
        }));
    }
}
