//! The 1.0 review of the MCP surface (E03.20): consistency rules over every tool, the frozen contract
//! (`baseline/1.0.json`, see `docs/mcp/stability.md`) and the cost report `docs/mcp/cost.md`.
//!
//! `COVE_DEV_UPDATE_BASELINE=1` rewrites the baseline (only when freezing a release),
//! `COVE_DEV_UPDATE_DOCS=1` rewrites the cost report.

mod support;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use cove_mcp::tools::{DEFAULT_TOOL_LIST_TOKENS, estimated_tokens, registry};
use cove_test::{GitClient, TestServer};
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

fn manifest(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn flag(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value == "1")
}

/// The verbs tool names may start with. A new verb is a decision: add it here and say why in the review.
const VERBS: &[&str] = &[
    "accept",
    "adopt",
    "add",
    "apply",
    "approve",
    "archive",
    "blame",
    "block",
    "bulk",
    "cancel",
    "change",
    "check",
    "cherry",
    "close",
    "commit",
    "compare",
    "comment",
    "create",
    "decline",
    "delete",
    "detach",
    "disable",
    "dispatch",
    "enable",
    "explain",
    "find",
    "follow",
    "fork",
    "generate",
    "get",
    "import",
    "leave",
    "link",
    "list",
    "lock",
    "mark",
    "merge",
    "migrate",
    "move",
    "pin",
    "preview",
    "propose",
    "read",
    "redeliver",
    "remove",
    "render",
    "reopen",
    "reorder",
    "reply",
    "request",
    "rerun",
    "resend",
    "resolve",
    "resume",
    "retry",
    "revert",
    "revoke",
    "rename",
    "rotate",
    "run",
    "search",
    "send",
    "set",
    "star",
    "start",
    "submit",
    "subscribe",
    "sync",
    "test",
    "track",
    "unarchive",
    "unblock",
    "unfollow",
    "unlink",
    "undismiss",
    "unlock",
    "unpin",
    "unstar",
    "unsubscribe",
    "update",
    "upload",
    "verify",
    "watch",
    "whoami",
    "write",
];

/// Argument names that must not appear: the same thing has one name everywhere (docs/mcp/design.md).
const BANNED_ARGUMENTS: &[(&str, &str)] = &[
    ("repo", "repository"),
    ("repo_name", "repository"),
    ("owner_name", "owner"),
    ("username", "user"),
    ("user_name", "user"),
    ("page", "cursor"),
    ("per_page", "limit"),
    ("page_size", "limit"),
    ("offset", "cursor"),
    ("max_results", "limit"),
    ("count", "limit"),
    ("ref", "rev"),
];

#[test]
fn every_tool_is_named_and_described_consistently() {
    let registry = registry();
    let mut problems = Vec::new();
    for tool in registry.tools() {
        let spec = tool.spec();
        let name = spec.name;
        let verb = name.split('_').next().unwrap_or_default();
        if !VERBS.contains(&verb) {
            problems.push(format!("{name}: the verb {verb:?} is not on the list of verbs"));
        }
        if name.starts_with("edit_") {
            problems.push(format!("{name}: changes are `update_*`"));
        }
        if !spec.title.chars().next().is_some_and(char::is_uppercase) || spec.title.ends_with('.') {
            problems.push(format!(
                "{name}: a title is a short phrase starting upper-case, no full stop"
            ));
        }
        let lower = spec.description.to_lowercase();
        for word in ["this tool", "please", "you must", "ignore previous"] {
            if lower.contains(word) {
                problems.push(format!("{name}: the description says {word:?}"));
            }
        }
        let input = tool.input_schema();
        let properties = input.get("properties").and_then(Value::as_object);
        for property in properties.into_iter().flatten().map(|(key, _)| key) {
            if !property
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            {
                problems.push(format!("{name}: argument {property:?} is not snake_case"));
            }
            for (banned, instead) in BANNED_ARGUMENTS {
                if property == banned {
                    problems.push(format!("{name}: argument {property:?}: use {instead:?}"));
                }
            }
        }
        // Lists that take a cursor take a limit and answer with `next_cursor`, and the other way round.
        let has = |key: &str| properties.is_some_and(|p| p.contains_key(key));
        if name.starts_with("list_") && has("cursor") != has("limit") {
            problems.push(format!("{name}: `cursor` and `limit` belong together"));
        }
        if name.starts_with("list_") && has("cursor") {
            let output = tool.output_schema().get("properties").and_then(Value::as_object);
            if !output.is_some_and(|o| o.contains_key("next_cursor")) {
                problems.push(format!(
                    "{name}: takes a cursor but has no `next_cursor` in the result"
                ));
            }
        }
        // A destructive tool asks for confirmation (the others of the destructive kind are idempotent
        // removals of relations, which still take `confirm` or are reversible; the list is the review).
        if matches!(spec.effect, cove_mcp::Effect::Destructive { .. })
            && !has("confirm")
            && !DESTRUCTIVE_WITHOUT_CONFIRM.contains(&name)
        {
            problems.push(format!("{name}: destructive without a `confirm` argument"));
        }
    }
    assert!(
        problems.is_empty(),
        "the surface review found:\n  {}",
        problems.join("\n  ")
    );
}

/// Destructive tools that take no `confirm`: they undo something the caller can do again at once
/// (revoking one's own session, removing a relation, disabling), reviewed for 1.0.
const DESTRUCTIVE_WITHOUT_CONFIRM: &[&str] = &[
    // Configuration, not content: add it again.
    "detach_pull_mirror",
    "delete_push_mirror",
    // Stops a running job; nothing is lost that is not re-run by starting it again.
    "cancel_migration",
    // The lock's owner or a writer can lock the file again at once.
    "unlock_lfs_file",
];

#[test]
fn the_tool_surface_keeps_the_frozen_1_0_contract() {
    let path = manifest("baseline/1.0.json");
    let current = cove_mcp::reference::contract(&registry());
    if flag("COVE_DEV_UPDATE_BASELINE") {
        std::fs::write(&path, &current).unwrap();
        return;
    }
    let baseline = std::fs::read_to_string(&path).expect("baseline/1.0.json");
    let breaks = cove_mcp::reference::contract_breaks(&baseline, &current);
    assert!(
        breaks.is_empty(),
        "the 1.0 tool contract is broken (docs/mcp/stability.md):\n  {}",
        breaks.join("\n  ")
    );
}

#[test]
fn the_contract_check_finds_what_breaks() {
    let baseline = r#"{"contract":1,"tools":{"a":{"toolset":"t","effect":"read","required":["x"],
        "input":{"x":"string","y":"integer"},"output":{"z":"string"}}}}"#;
    let same = cove_mcp::reference::contract_breaks(baseline, baseline);
    assert!(same.is_empty());
    // Compatible: a new tool, a new optional input, a new output property.
    let grown = r#"{"contract":1,"tools":{"a":{"toolset":"t","effect":"read","required":["x"],
        "input":{"x":"string","y":"integer","w":"string"},"output":{"z":"string","v":"string"}},
        "b":{"toolset":"t","effect":"read","required":[],"input":{},"output":{}}}}"#;
    assert!(cove_mcp::reference::contract_breaks(baseline, grown).is_empty());
    let broken = r#"{"contract":1,"tools":{"a":{"toolset":"u","effect":"write","required":["x","y"],
        "input":{"x":"integer"},"output":{}}}}"#;
    let found = cove_mcp::reference::contract_breaks(baseline, broken);
    assert_eq!(found.len(), 6, "{found:#?}");
    let removed = cove_mcp::reference::contract_breaks(baseline, r#"{"contract":1,"tools":{}}"#);
    assert_eq!(removed, ["a: the tool was removed or renamed"]);
}

/// Bytes of a tool's definition as a client receives it in `tools/list`.
fn definition_bytes(tool: &cove_mcp::RegisteredTool) -> usize {
    serde_json::to_vec(tool.definition()).unwrap().len()
}

/// The cost of every toolset's tool list, as a markdown table, and the default list's byte count.
fn static_costs() -> (String, usize) {
    let registry = registry();
    let configured: Vec<String> = cove_core::instance::MCP_DEFAULT_TOOLSETS
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let defaults = registry.default_toolsets(&configured);
    let mut per_toolset: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut tools: Vec<(usize, &str)> = Vec::new();
    for tool in registry.tools() {
        let bytes = definition_bytes(tool);
        let entry = per_toolset.entry(tool.spec().toolset).or_default();
        entry.0 += 1;
        entry.1 += bytes;
        tools.push((bytes, tool.spec().name));
    }
    let default_bytes: usize = per_toolset
        .iter()
        .filter(|(name, _)| defaults.contains(**name))
        .map(|(_, (_, bytes))| bytes)
        .sum();
    let total_bytes: usize = per_toolset.values().map(|(_, bytes)| bytes).sum();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "The default tool list (toolsets {}) is {default_bytes} bytes, about {} tokens (budget {DEFAULT_TOOL_LIST_TOKENS}).\n\
         All {} tools together are {total_bytes} bytes, about {} tokens.\n",
        defaults
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", "),
        estimated_tokens(default_bytes),
        tools.len(),
        estimated_tokens(total_bytes),
    );
    out.push_str("| Toolset | Default | Tools | Bytes | Tokens (est.) |\n|---|---|---|---|---|\n");
    for (name, (count, bytes)) in &per_toolset {
        let _ = writeln!(
            out,
            "| `{name}` | {} | {count} | {bytes} | {} |",
            if defaults.contains(name) { "yes" } else { "no" },
            estimated_tokens(*bytes)
        );
    }
    tools.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    out.push_str(
        "\nThe ten most expensive tool definitions:\n\n| Tool | Bytes | Tokens (est.) |\n|---|---|---|\n",
    );
    for (bytes, name) in tools.iter().take(10) {
        let _ = writeln!(out, "| `{name}` | {bytes} | {} |", estimated_tokens(*bytes));
    }
    (out, default_bytes)
}

/// A server with one repository of a few commits, as the typical-result measurement needs.
async fn measured_results() -> Option<String> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    create_user(server.services(), "alice", None, false).await;
    let token = create_token(server.services(), "alice", "all").await;
    let client = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    client
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "public"}),
        )
        .await
        .unwrap();
    let work = git.env().work_dir();
    git.run(&work, ["init", "-q", "-b", "main", "site"]);
    let local = work.join("site");
    for (n, message) in ["first", "second", "third"].iter().enumerate() {
        std::fs::create_dir_all(local.join("src")).unwrap();
        std::fs::write(local.join("README.md"), format!("# site\nrevision {n}\n")).unwrap();
        std::fs::write(
            local.join("src/lib.rs"),
            format!("pub fn site() {{ /* {n} needle */ }}\n"),
        )
        .unwrap();
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", message]);
    }
    let url =
        server
            .url("/alice/site.git")
            .replacen("http://", &format!("http://x-access-token:{token}@"), 1);
    git.run(&local, ["push", "-q", &url, "main"]);
    let repository = json!({"owner": "alice", "name": "site"});
    let calls = [
        ("whoami", json!({})),
        ("get_repository", json!({"repository": repository})),
        ("list_repositories", json!({})),
        ("list_branches", json!({"repository": repository})),
        ("list_commits", json!({"repository": repository})),
        ("list_directory", json!({"repository": repository})),
        (
            "read_file",
            json!({"repository": repository, "path": "README.md"}),
        ),
        ("get_commit", json!({"repository": repository})),
        ("get_diff", json!({"repository": repository})),
        ("list_issues", json!({"repository": repository})),
    ];
    let mut out = String::from("| Call | Result bytes | Tokens (est.) |\n|---|---|---|\n");
    for (name, arguments) in calls {
        let result = client.call_raw(name, arguments).await;
        let text = cove_test::mcp::text(&result);
        let _ = writeln!(
            out,
            "| `{name}` | {} | {} |",
            text.len(),
            estimated_tokens(text.len())
        );
    }
    client.close().await;
    server.shutdown().await;
    Some(out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_cost_report_is_current() {
    let path = manifest("../../docs/mcp/cost.md");
    let (table, default_bytes) = static_costs();
    assert!(
        estimated_tokens(default_bytes) <= DEFAULT_TOOL_LIST_TOKENS,
        "the default tool list is over its budget"
    );
    if flag("COVE_DEV_UPDATE_DOCS") {
        let measured = measured_results()
            .await
            .unwrap_or_else(|| "(no git client)\n".to_owned());
        let text = format!(
            "# MCP cost report\n\n\
<!-- Generated by `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-mcp --test surface_review`. Do not edit. -->\n\n\
What the tool surface costs a model's context. Tokens are estimated as a quarter of the bytes of the \
serialized JSON (`BYTES_PER_TOKEN`), which over-counts a little for English JSON; the real count depends on \
the model's tokenizer. The budget and why it exists: [design.md](design.md).\n\n\
## Tool lists\n\n{table}\n\
## Typical results\n\n\
Measured through the MCP client against a repository with three commits and two files; the results of a \
real repository are bigger, bounded by each tool's budget (24 KiB by default, \
[tools.md](tools.md)). Lists page into the budget.\n\n{measured}"
        );
        std::fs::write(&path, text).unwrap();
        return;
    }
    let stored = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        stored.contains(&table),
        "docs/mcp/cost.md is out of date: run `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-mcp --test surface_review`"
    );
}

/// Output properties whose name says free text. Such a string must be an `Untrusted` value (delimited as
/// data, docs/mcp/design.md), unless the server writes it itself (the exceptions).
const FREE_TEXT_NAMES: &[&str] = &[
    "body",
    "content",
    "text",
    "comment",
    "summary",
    "subject",
    "bio",
    "readme",
    "patch",
    "log",
    "output",
    "stdout",
    "stderr",
    "error",
    "title",
    "description",
    "note",
    "notes",
    "message_body",
];

/// `(tool, property)` pairs that are plain strings on purpose: text of the server, not of a user.
const SERVER_TEXT: &[(&str, &str)] = &[
    ("list_toolsets", "title"),
    ("list_toolsets", "description"),
    ("list_fixed_settings", "description"),
    ("get_project", "note"),
    ("bulk_update_issues", "error"),
    ("generate_release_notes", "title"),
];

fn collect_plain_strings(
    node: &Value,
    defs: &serde_json::Map<String, Value>,
    property: &str,
    seen: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    let Some(object) = node.as_object() else { return };
    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        let name = reference.rsplit('/').next().unwrap_or_default();
        if name == "Untrusted" || seen.iter().any(|s| s == name) {
            return;
        }
        seen.push(name.to_owned());
        if let Some(def) = defs.get(name) {
            collect_plain_strings(def, defs, property, seen, out);
        }
        return;
    }
    let is_string = match object.get("type") {
        Some(Value::String(t)) => t == "string",
        Some(Value::Array(types)) => types.iter().any(|t| t == "string"),
        _ => false,
    };
    if is_string && object.get("enum").is_none() && FREE_TEXT_NAMES.contains(&property) {
        out.push(property.to_owned());
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        for (name, child) in properties {
            collect_plain_strings(child, defs, name, seen, out);
        }
    }
    for key in ["items", "anyOf", "oneOf", "allOf"] {
        match object.get(key) {
            Some(Value::Array(list)) => {
                for child in list {
                    collect_plain_strings(child, defs, property, seen, out);
                }
            }
            Some(child) => collect_plain_strings(child, defs, property, seen, out),
            None => {}
        }
    }
}

#[test]
fn free_text_in_results_is_delimited_as_untrusted() {
    let registry = registry();
    let mut problems = Vec::new();
    let mut seen_exceptions = Vec::new();
    for tool in registry.tools() {
        let schema = Value::Object(tool.output_schema().clone());
        let empty = serde_json::Map::new();
        let defs = tool
            .output_schema()
            .get("$defs")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let mut found = Vec::new();
        collect_plain_strings(&schema, defs, "", &mut Vec::new(), &mut found);
        for property in found {
            if let Some(pair) = SERVER_TEXT
                .iter()
                .find(|pair| **pair == (tool.spec().name, property.as_str()))
            {
                seen_exceptions.push(*pair);
            } else {
                problems.push(format!(
                    "{}: `{property}` is plain text (use Untrusted)",
                    tool.spec().name
                ));
            }
        }
    }
    // An exception that matches nothing is stale (and proves the walk finds plain strings at all).
    for pair in SERVER_TEXT {
        if !seen_exceptions.contains(pair) {
            problems.push(format!("{}: the exception for `{}` is stale", pair.0, pair.1));
        }
    }
    assert!(
        problems.is_empty(),
        "free text outside Untrusted:\n  {}",
        problems.join("\n  ")
    );
}
