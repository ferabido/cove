//! Architecture rules over the dependency graph of the workspace (`cargo metadata`).
//!
//! The rules are a table: M02 adds the interface rules (interface crates depend on `cove-core` only).

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// Which dependencies a rule is about.
enum Target {
    /// Any package whose source contains this text (the rgit git repository).
    Source(&'static str),
    /// The package with this name.
    Package(&'static str),
}

/// Only the listed workspace members may depend directly (normal, dev or build) on the target.
struct Rule {
    name: &'static str,
    target: Target,
    allowed: &'static [&'static str],
}

const RULES: &[Rule] = &[
    Rule {
        name: "only cove-git depends on rgit",
        target: Target::Source("github.com/BaamStudios/rgit"),
        allowed: &["cove-git"],
    },
    Rule {
        name: "only cove-store depends on sqlx",
        target: Target::Package("sqlx"),
        allowed: &["cove-store"],
    },
];

/// Only the workspace members with their declared dependencies (`--no-deps`): the rules are about direct
/// dependencies, and resolving the whole graph would need packages of other platforms that a build on this
/// one never downloads.
fn metadata() -> Value {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--no-deps", "--offline"])
        .current_dir(&root)
        .output()
        .expect("run cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse cargo metadata")
}

/// Violations as `(rule, member, dependency)` for the given metadata.
fn violations(meta: &Value) -> Vec<(String, String, String)> {
    let members: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let mut found = Vec::new();
    for package in meta["packages"].as_array().unwrap() {
        if !members.contains(package["id"].as_str().unwrap()) {
            continue;
        }
        let member = package["name"].as_str().unwrap();
        for dep in package["dependencies"].as_array().unwrap() {
            let dep_name = dep["name"].as_str().unwrap();
            let source = dep["source"].as_str().unwrap_or("");
            for rule in RULES {
                let hit = match rule.target {
                    Target::Source(text) => source.contains(text),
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
    // Guards against a rule that matches nothing: the allowed crates do have the dependencies.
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
    assert!(has("cove-git", "rgit-lib"));
    assert!(has("cove-store", "sqlx"));
}
