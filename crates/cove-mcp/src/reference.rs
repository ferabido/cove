//! What is generated from the registry: the tool reference `docs/mcp/tools.md` and the schema snapshots
//! in `crates/cove-mcp/snapshots/` (both checked by tests that fail on any difference).

use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::registry::{Effect, RegisteredTool, Registry};

/// The snapshot of a tool's schemas: `{"input": ..., "output": ...}` with every object's keys sorted,
/// as pretty JSON ending in a newline. Equal schemas give equal text whatever order the generator used.
pub fn schema_snapshot(tool: &RegisteredTool) -> String {
    let snapshot = serde_json::json!({
        "input": Value::Object(tool.input_schema().clone()),
        "output": Value::Object(tool.output_schema().clone()),
    });
    let mut text = serde_json::to_string_pretty(&canonical(snapshot)).unwrap_or_default();
    text.push('\n');
    text
}

/// `value` with the keys of every object in sorted order.
fn canonical(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut sorted = Map::new();
            for (key, value) in entries {
                sorted.insert(key, canonical(value));
            }
            Value::Object(sorted)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonical).collect()),
        other => other,
    }
}

/// The tool reference `docs/mcp/tools.md`.
pub fn tools_markdown(registry: &Registry) -> String {
    let mut out = String::new();
    out.push_str(
        "# MCP tool reference\n\n\
<!-- Generated from the tool registry of crates/cove-mcp. Do not edit: run `just docs`\n\
     (or `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-mcp --test reference`). -->\n\n\
Every tool of the MCP server at `/mcp`, by toolset. How tools are designed: [design.md](design.md).\n\
A tool exists for a connection only when its toolset is enabled and the connection's token has one of\n\
its scopes; the services still decide every call. Results are JSON objects (`structuredContent`, with\n\
the same JSON as text); errors are results with `isError: true` and the text\n\
`{\"error\": {\"code\", \"message\", ...}}`.\n\n",
    );
    out.push_str("| Toolset | Default | Tools | Description |\n|---|---|---|---|\n");
    for toolset in registry.toolsets() {
        let tools: Vec<String> = registry
            .tools()
            .iter()
            .filter(|tool| tool.spec().toolset == toolset.name)
            .map(|tool| format!("`{}`", tool.spec().name))
            .collect();
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} |",
            toolset.name,
            if cove_core::instance::MCP_DEFAULT_TOOLSETS.contains(&toolset.name) {
                "yes"
            } else {
                "no"
            },
            if tools.is_empty() {
                "(none yet)".to_owned()
            } else {
                tools.join(", ")
            },
            toolset.description
        );
    }
    for toolset in registry.toolsets() {
        let tools: Vec<&RegisteredTool> = registry
            .tools()
            .iter()
            .filter(|tool| tool.spec().toolset == toolset.name)
            .collect();
        if tools.is_empty() {
            continue;
        }
        let _ = write!(
            out,
            "\n## Toolset `{}`: {}\n\n{}\n",
            toolset.name, toolset.title, toolset.description
        );
        for tool in tools {
            tool_section(&mut out, tool);
        }
    }
    out
}

fn tool_section(out: &mut String, tool: &RegisteredTool) {
    let spec = tool.spec();
    let _ = write!(
        out,
        "\n### `{}`: {}\n\n{}\n\n",
        spec.name, spec.title, spec.description
    );
    let effect = match spec.effect {
        Effect::Read => "read-only".to_owned(),
        Effect::Write { idempotent } => {
            format!("writes{}", if idempotent { ", idempotent" } else { "" })
        }
        Effect::Destructive { idempotent } => {
            format!("destructive{}", if idempotent { ", idempotent" } else { "" })
        }
    };
    let scopes = if spec.scopes.is_empty() {
        "none".to_owned()
    } else {
        spec.scopes
            .iter()
            .map(|scope| format!("`{scope}`"))
            .collect::<Vec<_>>()
            .join(" or ")
    };
    let _ = writeln!(
        out,
        "- Effect: {effect}{}",
        if spec.open_world { ", open world" } else { "" }
    );
    let _ = writeln!(out, "- Token scopes: {scopes}");
    let _ = writeln!(out, "- Output budget: {} KiB", spec.budget.bytes() / 1024);
    out.push_str("\nArguments:\n\n");
    properties_table(out, tool.input_schema(), "Argument");
    out.push_str("\nResult:\n\n");
    properties_table(out, tool.output_schema(), "Field");
    let _ = writeln!(
        out,
        "\nSchemas: [`snapshots/{}.json`](../../crates/cove-mcp/snapshots/{}.json)",
        spec.name, spec.name
    );
}

/// A table of the top-level properties of an object schema.
fn properties_table(out: &mut String, schema: &Map<String, Value>, what: &str) {
    let properties = schema.get("properties").and_then(Value::as_object);
    let Some(properties) = properties.filter(|properties| !properties.is_empty()) else {
        out.push_str("(none)\n");
        return;
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let defs = schema.get("$defs").and_then(Value::as_object);
    let _ = writeln!(
        out,
        "| {what} | Type | Required | Description |\n|---|---|---|---|"
    );
    let mut names: Vec<&String> = properties.keys().collect();
    names.sort_by_key(|name| (!required.contains(&name.as_str()), name.as_str()));
    for name in names {
        let property = &properties[name];
        let description = property
            .get("description")
            .and_then(Value::as_str)
            .or_else(|| {
                resolve(property, defs)
                    .and_then(|def| def.get("description"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("")
            .replace('\n', " ")
            .replace('|', "\\|");
        let _ = writeln!(
            out,
            "| `{name}` | {} | {} | {description} |",
            type_name(property, defs).replace('|', "\\|"),
            if required.contains(&name.as_str()) {
                "yes"
            } else {
                "no"
            }
        );
    }
}

/// The definition a `$ref` points to.
fn resolve<'a>(schema: &'a Value, defs: Option<&'a Map<String, Value>>) -> Option<&'a Value> {
    let name = schema.get("$ref")?.as_str()?.strip_prefix("#/$defs/")?;
    defs?.get(name)
}

/// A short type name of a schema: `string`, `integer or null`, `array of UserItem`, `UserArg`.
fn type_name(schema: &Value, defs: Option<&Map<String, Value>>) -> String {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        // Objects by their name (their fields are in the snapshot); anything else by what it is.
        return match resolve(schema, defs) {
            Some(def) if def.get("type").and_then(Value::as_str) != Some("object") => type_name(def, defs),
            _ => reference.rsplit('/').next().unwrap_or(reference).to_owned(),
        };
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(variants) = schema.get(key).and_then(Value::as_array) {
            return variants
                .iter()
                .map(|variant| type_name(variant, defs))
                .collect::<Vec<_>>()
                .join(" or ");
        }
    }
    if let Some(value) = schema.get("const") {
        return format!("`{value}`");
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        return values
            .iter()
            .map(|value| format!("`{value}`"))
            .collect::<Vec<_>>()
            .join(", ");
    }
    let one = |name: &str| -> String {
        if name == "array" {
            let items = schema
                .get("items")
                .map_or_else(|| "any".to_owned(), |items| type_name(items, defs));
            format!("array of {items}")
        } else {
            name.to_owned()
        }
    };
    match schema.get("type") {
        Some(Value::String(name)) => one(name),
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(Value::as_str)
            .map(one)
            .collect::<Vec<_>>()
            .join(" or "),
        _ => "any".to_owned(),
    }
}

/// The compatibility contract of the tool surface (E03.20): per tool its toolset, effect, the shape of
/// every input and output property and the required inputs, as pretty JSON. `baseline/1.0.json` holds
/// the frozen 1.0 contract; [`contract_breaks`] compares the registry with it.
pub fn contract(registry: &Registry) -> String {
    let mut tools = Map::new();
    for tool in registry.tools() {
        let spec = tool.spec();
        let effect = match spec.effect {
            Effect::Read => "read",
            Effect::Write { .. } => "write",
            Effect::Destructive { .. } => "destructive",
        };
        let mut entry = Map::new();
        entry.insert("toolset".into(), spec.toolset.into());
        entry.insert("effect".into(), effect.into());
        entry.insert("required".into(), required_names(tool.input_schema()).into());
        entry.insert("input".into(), shapes(tool.input_schema()).into());
        entry.insert("output".into(), shapes(tool.output_schema()).into());
        tools.insert(spec.name.to_owned(), Value::Object(entry));
    }
    let mut text = serde_json::to_string_pretty(&canonical(serde_json::json!({
        "contract": 1,
        "tools": Value::Object(tools),
    })))
    .unwrap_or_default();
    text.push('\n');
    text
}

fn required_names(schema: &Map<String, Value>) -> Vec<String> {
    let mut names: Vec<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Property name to the shape of its schema.
fn shapes(schema: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (name, property) in properties {
            out.insert(name.clone(), shape(property).into());
        }
    }
    out
}

/// The shape of a schema: the type, the referenced definition or the sorted alternatives. Descriptions,
/// bounds and enumerated values do not count, so adding a value or rewording is compatible.
fn shape(schema: &Value) -> String {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return reference.rsplit('/').next().unwrap_or(reference).to_owned();
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(variants) = schema.get(key).and_then(Value::as_array) {
            let mut parts: Vec<String> = variants.iter().map(shape).collect();
            parts.sort();
            parts.dedup();
            return parts.join("|");
        }
    }
    match schema.get("type") {
        Some(Value::String(name)) if name == "array" => format!(
            "array<{}>",
            schema.get("items").map_or_else(|| "any".to_owned(), shape)
        ),
        Some(Value::String(name)) => name.clone(),
        Some(Value::Array(names)) => {
            let mut names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
            names.sort_unstable();
            names.join("|")
        }
        _ if schema.get("enum").is_some() || schema.get("const").is_some() => "enum".to_owned(),
        _ => "any".to_owned(),
    }
}

/// What breaks the frozen contract `baseline` (the text of `baseline/1.0.json`) in `current` (the output
/// of [`contract`]): a removed tool, a moved toolset, a changed effect, a removed or retyped input or
/// output property, an input that became required. New tools, new optional inputs and new output
/// properties are compatible. Empty when nothing breaks.
pub fn contract_breaks(baseline: &str, current: &str) -> Vec<String> {
    let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
    let (baseline, current) = (parse(baseline), parse(current));
    let mut breaks = Vec::new();
    let empty = Map::new();
    let base_tools = baseline["tools"].as_object().unwrap_or(&empty);
    let now_tools = current["tools"].as_object().unwrap_or(&empty);
    for (name, old) in base_tools {
        let Some(new) = now_tools.get(name) else {
            breaks.push(format!("{name}: the tool was removed or renamed"));
            continue;
        };
        for key in ["toolset", "effect"] {
            if old[key] != new[key] {
                breaks.push(format!("{name}: {key} changed from {} to {}", old[key], new[key]));
            }
        }
        let old_required: Vec<&Value> = old["required"].as_array().into_iter().flatten().collect();
        for required in new["required"].as_array().into_iter().flatten() {
            if !old_required.contains(&required) {
                breaks.push(format!("{name}: input {required} became required"));
            }
        }
        for side in ["input", "output"] {
            for (property, old_shape) in old[side].as_object().unwrap_or(&empty) {
                match new[side].get(property) {
                    None => breaks.push(format!("{name}: {side} property {property} was removed")),
                    Some(new_shape) if new_shape != old_shape => breaks.push(format!(
                        "{name}: {side} property {property} changed from {old_shape} to {new_shape}"
                    )),
                    Some(_) => {}
                }
            }
        }
    }
    breaks
}
