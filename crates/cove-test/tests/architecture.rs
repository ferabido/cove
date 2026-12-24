//! Architecture rules (ADR 0003, docs/dev/services.md), checked on every CI run:
//!
//! 1. Foundations: only `cove-git` depends on ferabido, only `cove-store` on sqlx (rule table over
//!    `cargo metadata`).
//! 2. Interfaces (`cove-mcp`, `cove-transport`, `cove-auth-web`, `cove-web`, later `cove-api`) depend
//!    among the workspace crates on `cove-core` only (and on `cove-auth-web`, the browser sessions the web
//!    UI builds on; tests may also use `cove-test`), and never on sqlx, `cove-store`, `cove-git` or ferabido.
//! 3. The sources of the interfaces contain no SQL and no path into sqlx, `cove-store`, `cove-git` or ferabido.
//! 4. The sources of `cove-core` contain no path into ferabido: the services call the typed operations of
//!    `cove-git` (`RepoStorage`), never the library (and `cove-git` re-exports none of its types).
//!
//! 5. Leaf foundations (`cove-markup`): depend on no workspace crate, no sqlx and no ferabido, and their
//!    sources hold no SQL and no path into the layers (HTML in, HTML out: text and ids only).
//!
//! Each check is also run on a planted violation, so a rule that silently matches nothing fails.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

/// Which dependencies a foundation rule is about.
enum Target {
    /// Any package of the ferabido library (see [`is_ferabido`]).
    Ferabido,
    /// The package with this name.
    Package(&'static str),
}

/// Only the listed workspace members may depend directly (normal, dev or build) on the target.
struct Rule {
    name: &'static str,
    target: Target,
    allowed: &'static [&'static str],
}

/// Whether a package belongs to the ferabido library: `ferabido` and `ferabido-*`, whatever the source
/// (crates.io, or a local checkout through `[patch]`). `ferabido-cove` is this project's own binary crate.
fn is_ferabido(package: &str) -> bool {
    package == "ferabido" || (package.starts_with("ferabido-") && package != "ferabido-cove")
}

const RULES: &[Rule] = &[
    Rule {
        name: "only cove-git depends on ferabido",
        target: Target::Ferabido,
        allowed: &["cove-git"],
    },
    Rule {
        name: "only cove-store depends on sqlx",
        target: Target::Package("sqlx"),
        allowed: &["cove-store"],
    },
];

/// The interface crates. Crates of later milestones are listed already: the rules apply as soon as they
/// exist.
const INTERFACES: &[&str] = &[
    "cove-mcp",
    "cove-transport",
    "cove-auth-web",
    "cove-web",
    "cove-api",
];

/// Foundation crates that depend on no other workspace crate: they take text and ids and return HTML
/// (`cove-markup`), or deliver finished messages (`cove-mail`).
const LEAF_FOUNDATIONS: &[&str] = &["cove-markup", "cove-mail"];

/// The workspace crates an interface may depend on (normal and build dependencies): the services, and the
/// browser sessions over HTTP (an interface itself, which holds no rules either).
/// `cove-markup` is a leaf foundation (text in, sanitized HTML out) the pages render user content with.
const INTERFACE_MAY_USE: &[&str] = &["cove-core", "cove-auth-web", "cove-markup"];

/// The workspace crates an interface's tests may also depend on (dev-dependencies).
const INTERFACE_TESTS_MAY_USE: &[&str] = &["cove-core", "cove-auth-web", "cove-markup", "cove-test"];

/// Packages an interface never depends on, in any kind of dependency.
const INTERFACE_NEVER_USES: &[&str] = &["sqlx", "cove-store", "cove-git"];

/// Identifiers that must not appear in the code of an interface (outside comments and strings): the
/// crates below `cove-core`.
const FORBIDDEN_PATHS: &[&str] = &[
    "sqlx",
    "cove_store",
    "cove_git",
    "ferabido",
    "ferabido_lib",
    "ferabido_server",
    "ferabido_porcelain",
    "ferabido_ingest",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Only the workspace members with their declared dependencies (`--no-deps`): the rules are about direct
/// dependencies, and resolving the whole graph would need packages of other platforms that a build on this
/// one never downloads.
fn metadata() -> Value {
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(workspace_root())
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse cargo metadata")
}

/// The workspace members of the metadata, as package objects.
fn members(meta: &Value) -> Vec<&Value> {
    let ids: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    meta["packages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| ids.contains(p["id"].as_str().unwrap()))
        .collect()
}

/// Violations of the foundation rules as `(rule, member, dependency)`.
fn violations(meta: &Value) -> Vec<(String, String, String)> {
    let mut found = Vec::new();
    for package in members(meta) {
        let member = package["name"].as_str().unwrap();
        for dep in package["dependencies"].as_array().unwrap() {
            let dep_name = dep["name"].as_str().unwrap();
            for rule in RULES {
                let hit = match rule.target {
                    Target::Ferabido => is_ferabido(dep_name),
                    Target::Package(name) => dep_name == name,
                };
                if hit && !rule.allowed.contains(&member) {
                    found.push((rule.name.to_string(), member.to_string(), dep_name.to_string()));
                }
            }
        }
    }
    found
}

/// Violations of the interface rules as `(interface, dependency, why)`.
fn interface_violations(meta: &Value) -> Vec<(String, String, String)> {
    let members = members(meta);
    let names: BTreeSet<&str> = members.iter().map(|p| p["name"].as_str().unwrap()).collect();
    let mut found = Vec::new();
    for package in members
        .iter()
        .filter(|p| INTERFACES.contains(&p["name"].as_str().unwrap()))
    {
        let member = package["name"].as_str().unwrap();
        for dep in package["dependencies"].as_array().unwrap() {
            let dep_name = dep["name"].as_str().unwrap();
            let is_dev = dep["kind"].as_str() == Some("dev");
            let mut why = Vec::new();
            if INTERFACE_NEVER_USES.contains(&dep_name) {
                why.push("below cove-core".to_string());
            }
            if is_ferabido(dep_name) {
                why.push("ferabido".to_string());
            }
            let allowed = if is_dev {
                INTERFACE_TESTS_MAY_USE
            } else {
                INTERFACE_MAY_USE
            };
            if names.contains(dep_name) && !allowed.contains(&dep_name) {
                why.push(format!("workspace crate other than {}", allowed.join(", ")));
            }
            if !why.is_empty() {
                found.push((member.to_string(), dep_name.to_string(), why.join("; ")));
            }
        }
    }
    found
}

/// Violations of the leaf-foundation rule as `(crate, dependency)`.
fn leaf_violations(meta: &Value) -> Vec<(String, String)> {
    let members = members(meta);
    let names: BTreeSet<&str> = members.iter().map(|p| p["name"].as_str().unwrap()).collect();
    let mut found = Vec::new();
    for package in members
        .iter()
        .filter(|p| LEAF_FOUNDATIONS.contains(&p["name"].as_str().unwrap()))
    {
        let member = package["name"].as_str().unwrap();
        for dep in package["dependencies"].as_array().unwrap() {
            let dep_name = dep["name"].as_str().unwrap();
            let ferabido = is_ferabido(dep_name);
            if names.contains(dep_name) || INTERFACE_NEVER_USES.contains(&dep_name) || ferabido {
                found.push((member.to_string(), dep_name.to_string()));
            }
        }
    }
    found
}

#[test]
fn leaf_foundations_depend_on_no_workspace_crate() {
    let meta = metadata();
    assert!(
        members(&meta)
            .iter()
            .any(|p| LEAF_FOUNDATIONS.contains(&p["name"].as_str().unwrap())),
        "cove-markup is not a workspace member"
    );
    let found = leaf_violations(&meta);
    assert!(
        found.is_empty(),
        "leaf foundations (crate, dependency): {found:#?}"
    );

    // The rule catches planted dependencies.
    let dep = |name: &str, source: Option<&str>| json!({ "name": name, "kind": null, "source": source });
    let planted = json!({
        "workspace_members": ["cove-markup 0.1.0", "cove-core 0.1.0"],
        "packages": [
            { "id": "cove-markup 0.1.0", "name": "cove-markup", "dependencies": [
                dep("cove-core", None), dep("sqlx", Some("registry+x")), dep("comrak", Some("registry+x")) ] },
            { "id": "cove-core 0.1.0", "name": "cove-core", "dependencies": [] },
        ]
    });
    assert_eq!(
        leaf_violations(&planted),
        [
            ("cove-markup".to_string(), "cove-core".to_string()),
            ("cove-markup".to_string(), "sqlx".to_string())
        ]
    );
}

#[test]
fn leaf_foundation_sources_hold_no_sql_and_no_layers() {
    let root = workspace_root();
    let mut found = Vec::new();
    for leaf in LEAF_FOUNDATIONS {
        let dir = root.join("crates").join(leaf);
        let files = source_files(&dir);
        assert!(!files.is_empty(), "no sources under {}", dir.display());
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap();
            for violation in scan_source(&source) {
                found.push(format!(
                    "crates/{leaf}/{}:{violation}",
                    file.strip_prefix(&dir).unwrap().display()
                ));
            }
            for (at, _) in source.match_indices("cove_core") {
                found.push(format!(
                    "crates/{leaf}/{}: `cove_core` at byte {at}",
                    file.strip_prefix(&dir).unwrap().display()
                ));
            }
        }
    }
    assert!(
        found.is_empty(),
        "leaf foundations know no services:\n{}",
        found.join("\n")
    );
}

#[test]
fn dependency_rules_hold() {
    let meta = metadata();
    let found = violations(&meta);
    assert!(
        found.is_empty(),
        "architecture violations (rule, crate, dependency): {found:#?}"
    );
}

#[test]
fn the_rules_see_the_real_dependencies() {
    // Guards against a rule that matches nothing: the allowed crates do have the dependencies, and the
    // interfaces of the current milestones exist and use cove-core.
    let meta = metadata();
    let has = |member: &str, dep: &str| {
        meta["packages"].as_array().unwrap().iter().any(|p| {
            p["name"] == member
                && p["dependencies"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|d| d["name"] == dep)
        })
    };
    assert!(has("cove-git", "ferabido-lib"));
    assert!(has("cove-store", "sqlx"));
    assert!(has("cove-mcp", "cove-core"));
    assert!(has("cove-transport", "cove-core"));
    assert!(has("cove-web", "cove-core"));
    assert!(has("cove-auth-web", "cove-core"));
}

#[test]
fn interface_crates_depend_on_cove_core_only() {
    let meta = metadata();
    let found = interface_violations(&meta);
    assert!(
        found.is_empty(),
        "interface crates may depend on cove-core only (crate, dependency, why): {found:#?}"
    );
}

#[test]
fn the_dependency_rules_catch_planted_violations() {
    let dep = |name: &str, kind: Option<&str>, source: Option<&str>| json!({ "name": name, "kind": kind, "source": source });
    let package = |name: &str, deps: Vec<Value>| json!({ "id": format!("{name} 0.1.0"), "name": name, "dependencies": deps });
    let ferabido = Some("registry+https://github.com/rust-lang/crates.io-index");
    let meta = json!({
        "workspace_members": ["cove-mcp 0.1.0", "cove-core 0.1.0", "cove-store 0.1.0", "cove-test 0.1.0",
                              "cove-web 0.1.0"],
        "packages": [
            package("cove-mcp", vec![
                dep("cove-core", None, None),
                dep("cove-store", None, None),
                dep("sqlx", None, Some("registry+https://github.com/rust-lang/crates.io-index")),
                dep("ferabido-lib", None, ferabido),
                dep("cove-test", Some("dev"), None),
                dep("serde", None, Some("registry+https://github.com/rust-lang/crates.io-index")),
            ]),
            package("cove-web", vec![dep("cove-test", None, None), dep("cove-core", Some("build"), None)]),
            package("cove-core", vec![dep("cove-store", None, None)]),
            package("cove-store", vec![dep("sqlx", None, None)]),
            package("cove-test", vec![]),
        ]
    });
    let found: Vec<(String, String)> = interface_violations(&meta)
        .into_iter()
        .map(|(member, dep, _)| (member, dep))
        .collect();
    let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(
        found,
        [
            pair("cove-mcp", "cove-store"),
            pair("cove-mcp", "sqlx"),
            pair("cove-mcp", "ferabido-lib"),
            // cove-test is fine for tests, not as a normal dependency.
            pair("cove-web", "cove-test"),
        ]
    );
    let foundation: Vec<(String, String)> = violations(&meta)
        .into_iter()
        .map(|(_, member, dep)| (member, dep))
        .collect();
    assert_eq!(
        foundation,
        [pair("cove-mcp", "sqlx"), pair("cove-mcp", "ferabido-lib")]
    );
}

// ---------------------------------------------------------------------------------------------------
// Source scan of the interface crates.

/// A token of Rust source that the scan looks at.
#[derive(Debug, PartialEq)]
enum Token {
    /// An identifier or keyword, outside comments and literals.
    Ident(String, usize),
    /// The content of a string literal (normal, raw or byte), unescaped only as far as needed.
    Str(String, usize),
}

/// Splits Rust source into identifiers and string contents, skipping comments, character literals,
/// lifetimes, numbers and punctuation. Good enough for the scan, not a full lexer.
fn tokens(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let count_lines =
        |from: usize, to: usize, chars: &[char]| chars[from..to].iter().filter(|&&c| c == '\n').count();
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let start = i;
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            line += count_lines(start, i, &chars);
        } else if c == '"' {
            let start_line = line;
            let start = i;
            i += 1;
            let mut text = String::new();
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    // Keep escapes as written; skip the escaped character so `\"` does not end the literal.
                    text.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    text.push(chars[i]);
                    i += 1;
                }
            }
            i += 1;
            line += count_lines(start, i.min(chars.len()), &chars);
            out.push(Token::Str(text, start_line));
        } else if c == '\'' {
            // A character literal ('x', '\n', '\'', '\u{1F600}') or a lifetime ('a).
            if next == Some('\\') {
                // Skip the quote, the backslash and the escaped character, then up to the closing quote.
                i += 3;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if chars.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
            }
        } else if c.is_ascii_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let raw_prefix = matches!(word.as_str(), "r" | "br" | "cr");
            if raw_prefix && matches!(chars.get(i), Some('"' | '#')) {
                // A raw string: r"..." or r#"..."# with any number of hashes.
                let start_line = line;
                let from = i;
                let mut hashes = 0;
                while chars.get(i) == Some(&'#') {
                    hashes += 1;
                    i += 1;
                }
                if chars.get(i) != Some(&'"') {
                    // `r#ident`, a raw identifier.
                    let id_start = i;
                    while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                        i += 1;
                    }
                    out.push(Token::Ident(chars[id_start..i].iter().collect(), line));
                    continue;
                }
                i += 1;
                let content_start = i;
                loop {
                    if i >= chars.len() {
                        break;
                    }
                    if chars[i] == '"' && (1..=hashes).all(|k| chars.get(i + k) == Some(&'#')) {
                        break;
                    }
                    i += 1;
                }
                let text: String = chars[content_start..i.min(chars.len())].iter().collect();
                i = (i + 1 + hashes).min(chars.len());
                line += count_lines(from, i, &chars);
                out.push(Token::Str(text, start_line));
            } else if word == "b" && chars.get(i) == Some(&'\'') {
                // A byte literal b'x' or b'\n': skip it.
                i += if chars.get(i + 1) == Some(&'\\') { 3 } else { 2 };
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                i += 1;
            } else if word == "b" && chars.get(i) == Some(&'"') {
                // A byte string: the next round reads it as a string.
            } else {
                out.push(Token::Ident(word, line));
            }
        } else if c.is_ascii_digit() {
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Whether a string looks like an SQL statement: upper-case keywords in statement order, the way SQL is
/// written in `cove-store`.
fn looks_like_sql(text: &str) -> bool {
    let words: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let after = |first: &str, then: &[&str]| {
        words
            .iter()
            .position(|w| *w == first)
            .is_some_and(|at| words[at + 1..].iter().any(|w| then.contains(w)))
    };
    let next_is = |first: &str, then: &[&str]| {
        words
            .windows(2)
            .any(|pair| pair[0] == first && then.contains(&pair[1]))
    };
    after("SELECT", &["FROM"])
        || next_is("INSERT", &["INTO"])
        || after("UPDATE", &["SET"])
        || next_is("DELETE", &["FROM"])
        || next_is("CREATE", &["TABLE", "INDEX", "UNIQUE", "VIEW", "TRIGGER"])
        || next_is("DROP", &["TABLE", "INDEX", "VIEW", "TRIGGER"])
        || next_is("ALTER", &["TABLE"])
        || next_is("BEGIN", &["IMMEDIATE", "DEFERRED", "EXCLUSIVE", "TRANSACTION"])
        || words.contains(&"PRAGMA")
}

/// The ferabido crates, as paths in Rust code.
const FERABIDO_PATHS: &[&str] = &["ferabido", "ferabido_lib", "ferabido_server"];

/// Paths into ferabido in one source file of `cove-core`, as `line: what`.
fn scan_core_source(source: &str) -> Vec<String> {
    tokens(source)
        .into_iter()
        .filter_map(|token| match token {
            Token::Ident(word, line) if FERABIDO_PATHS.contains(&word.as_str()) => {
                Some(format!("{line}: path into `{word}`"))
            }
            _ => None,
        })
        .collect()
}

/// Violations in one source file, as `line: what`.
fn scan_source(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for token in tokens(source) {
        match token {
            Token::Ident(word, line) if FORBIDDEN_PATHS.contains(&word.as_str()) => {
                found.push(format!("{line}: path into `{word}`"));
            }
            Token::Str(text, line) if looks_like_sql(&text) => {
                found.push(format!("{line}: SQL in a string: {text:?}"));
            }
            _ => {}
        }
    }
    found
}

/// The Rust files of a crate's shipped code: `src/**/*.rs` and `build.rs`.
fn source_files(crate_dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, files);
            } else if path.extension().is_some_and(|e| e == "rs") {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    walk(&crate_dir.join("src"), &mut files);
    let build = crate_dir.join("build.rs");
    if build.is_file() {
        files.push(build);
    }
    files.sort();
    files
}

#[test]
fn interface_sources_hold_no_sql_and_no_lower_layers() {
    let root = workspace_root();
    let mut scanned = 0;
    let mut found = Vec::new();
    for interface in INTERFACES {
        let dir = root.join("crates").join(interface);
        for file in source_files(&dir) {
            scanned += 1;
            let source = std::fs::read_to_string(&file).unwrap();
            for violation in scan_source(&source) {
                found.push(format!(
                    "crates/{interface}/{}:{violation}",
                    file.strip_prefix(&dir).unwrap().display()
                ));
            }
        }
    }
    assert!(
        scanned >= 2,
        "no interface sources found under {}",
        root.display()
    );
    assert!(
        found.is_empty(),
        "interface crates translate only: no SQL, no sqlx, cove-store, cove-git or ferabido:\n{}",
        found.join("\n")
    );
}

#[test]
fn cove_core_calls_no_ferabido() {
    let dir = workspace_root().join("crates").join("cove-core");
    let files = source_files(&dir);
    assert!(
        files.len() >= 5,
        "no cove-core sources found under {}",
        dir.display()
    );
    let mut found = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        for violation in scan_core_source(&source) {
            found.push(format!(
                "crates/cove-core/{}:{violation}",
                file.strip_prefix(&dir).unwrap().display()
            ));
        }
    }
    assert!(
        found.is_empty(),
        "cove-core calls the typed operations of cove-git, never ferabido:\n{}",
        found.join("\n")
    );

    // The scan catches planted paths and ignores comments and strings.
    let planted = r#"
//! Never ferabido::Repository (comments are fine).
use cove_git::RepoStorage;
fn f(path: &str) {
    let name = "ferabido-cove and ferabido::open";
    let repo = ferabido::Repository::open(path);
    let lib = ferabido_lib::Repository::open(path);
}
"#;
    let lines: Vec<String> = scan_core_source(planted)
        .into_iter()
        .map(|f| f.split(':').next().unwrap().to_owned())
        .collect();
    assert_eq!(lines, ["6", "7"]);
}

#[test]
fn the_source_scan_catches_planted_violations() {
    let planted = r##"
//! Calls cove-core; never cove_store, sqlx or ferabido directly (comments are fine).
use cove_core::users;
use cove_store::users as db;
/* a block comment naming sqlx and "SELECT a FROM b" */
fn handler<'a>(x: &'a str) -> char {
    let ok = "Select a file from the list, then press Update to set it.";
    let quote = '"';
    let byte = b'\'';
    let rows = sqlx::query("SELECT id FROM users WHERE id = $1");
    let raw = r#"INSERT INTO users (name) VALUES ("x")"#;
    let repo = ferabido::Repository::open(x);
    let escaped = "a \" UPDATE users SET name = 1";
    'x'
}
"##;
    let found = scan_source(planted);
    let lines: Vec<&str> = found.iter().map(|f| f.split(':').next().unwrap()).collect();
    assert_eq!(lines, ["4", "10", "10", "11", "12", "13"], "{found:#?}");
    assert!(found[0].contains("cove_store"), "{found:#?}");
    assert!(found[1].contains("sqlx"), "{found:#?}");
    assert!(found[2].contains("SQL"), "{found:#?}");
    assert!(found[3].contains("INSERT INTO"), "{found:#?}");
    assert!(found[4].contains("ferabido"), "{found:#?}");
    assert!(found[5].contains("UPDATE users SET"), "{found:#?}");

    // Ordinary text is not SQL; SQL keywords are recognised in statement order.
    assert!(!looks_like_sql("Select a file from the list"));
    assert!(!looks_like_sql("Press UPDATE"));
    assert!(looks_like_sql("CREATE UNIQUE INDEX x ON y (z)"));
    assert!(looks_like_sql("PRAGMA foreign_keys = ON"));
}
