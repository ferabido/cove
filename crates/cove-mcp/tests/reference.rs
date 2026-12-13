//! The generated tool reference `docs/mcp/tools.md` (E03.10) matches the registry.
//! `COVE_DEV_UPDATE_DOCS=1` rewrites it (`just docs`).

use std::path::PathBuf;

#[test]
fn the_tool_reference_is_up_to_date() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/mcp/tools.md");
    let generated = cove_mcp::reference::tools_markdown(&cove_mcp::tools::registry());
    if std::env::var_os("COVE_DEV_UPDATE_DOCS").is_some_and(|value| value == "1") {
        std::fs::write(&path, &generated).unwrap();
        return;
    }
    let stored = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        stored == generated,
        "docs/mcp/tools.md is out of date: run `just docs` (or `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-mcp --test reference`)"
    );
}

#[test]
fn every_tool_follows_the_registry_rules() {
    let registry = cove_mcp::tools::registry();
    for tool in registry.tools() {
        let spec = tool.spec();
        let definition = tool.definition();
        assert_eq!(
            definition.input_schema.get("type"),
            Some(&"object".into()),
            "{}",
            spec.name
        );
        assert!(definition.output_schema.is_some(), "{}", spec.name);
        assert!(definition.annotations.is_some(), "{}", spec.name);
        assert!(
            spec.description.len() <= 600,
            "{}: keep descriptions short",
            spec.name
        );
        assert!(
            spec.description.ends_with('.'),
            "{}: descriptions are sentences",
            spec.name
        );
        if spec.effect.mutates() {
            assert!(
                !spec.scopes.is_empty(),
                "{}: a tool that mutates needs a scope",
                spec.name
            );
        }
    }
}
