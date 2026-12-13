//! Schema snapshots (E03.3): the input and output schema of every built-in tool, compared with
//! `crates/cove-mcp/snapshots/<tool>.json`. Any difference fails: a changed schema is a changed contract
//! with every client, so it is reviewed as a diff of the snapshot. `COVE_DEV_UPDATE_SNAPSHOTS=1` rewrites
//! the snapshots (and removes those of tools that no longer exist).

use std::collections::BTreeSet;
use std::path::PathBuf;

const UPDATE_VAR: &str = "COVE_DEV_UPDATE_SNAPSHOTS";

#[test]
fn every_tool_schema_matches_its_snapshot() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("snapshots");
    let update = std::env::var_os(UPDATE_VAR).is_some_and(|value| value == "1");
    let registry = cove_mcp::tools::registry();
    let mut failures = Vec::new();
    let mut expected_files = BTreeSet::new();
    if update {
        std::fs::create_dir_all(&dir).unwrap();
    }
    for tool in registry.tools() {
        let file = format!("{}.json", tool.spec().name);
        let path = dir.join(&file);
        expected_files.insert(file.clone());
        let snapshot = cove_mcp::reference::schema_snapshot(tool);
        if update {
            std::fs::write(&path, &snapshot).unwrap();
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(stored) if stored == snapshot => {}
            Ok(_) => failures.push(format!("{file}: the schema changed")),
            Err(_) => failures.push(format!("{file}: no snapshot")),
        }
    }
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".json") && !expected_files.contains(&name) {
            if update {
                std::fs::remove_file(entry.path()).unwrap();
            } else {
                failures.push(format!("{name}: a snapshot of a tool that does not exist"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "schema snapshots differ:\n  {}\nReview the change; if it is intended (and compatible, docs/mcp/design.md), \
         run `{UPDATE_VAR}=1 cargo test -p cove-mcp --test schemas` and commit the snapshots.",
        failures.join("\n  ")
    );
}

#[test]
fn snapshots_do_not_depend_on_key_order() {
    let registry = cove_mcp::tools::registry();
    let tool = registry.get("list_users").unwrap();
    let snapshot: serde_json::Value =
        serde_json::from_str(&cove_mcp::reference::schema_snapshot(tool)).unwrap();
    let keys: Vec<&String> = snapshot["input"]["properties"]
        .as_object()
        .unwrap()
        .keys()
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
}
