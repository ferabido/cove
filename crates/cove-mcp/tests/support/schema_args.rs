//! Arguments made from a tool's input schema, for sweeps and fuzz targets.

use serde_json::{Map, Value, json};

/// Arguments for `schema`'s required properties, naming the private repository `owner/name`.
pub fn arguments(schema: &Map<String, Value>, owner: &str, name: &str) -> Value {
    let defs = schema.get("$defs").and_then(Value::as_object);
    let mut out = Map::new();
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let properties = schema.get("properties").and_then(Value::as_object);
    for key in required {
        let property = properties
            .and_then(|p| p.get(key))
            .cloned()
            .unwrap_or(Value::Null);
        out.insert(key.to_owned(), fill(key, &property, defs, owner, name, 0));
    }
    // The repository is the point of the sweep: give it even when the tool takes it as optional.
    if let Some(properties) = properties
        && properties.contains_key("repository")
    {
        out.insert("repository".into(), json!({"owner": owner, "name": name}));
    }
    Value::Object(out)
}

pub fn fill(
    key: &str,
    schema: &Value,
    defs: Option<&Map<String, Value>>,
    owner: &str,
    name: &str,
    depth: usize,
) -> Value {
    if depth > 6 {
        return Value::Null;
    }
    if key == "repository" || key == "head_repository" {
        return json!({"owner": owner, "name": name});
    }
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let def = reference
            .strip_prefix("#/$defs/")
            .and_then(|n| defs?.get(n))
            .cloned()
            .unwrap_or(Value::Null);
        return fill(key, &def, defs, owner, name, depth + 1);
    }
    for variant in ["anyOf", "oneOf"] {
        if let Some(variants) = schema.get(variant).and_then(Value::as_array) {
            let pick = variants
                .iter()
                .find(|v| v.get("type").and_then(Value::as_str) != Some("null"))
                .unwrap_or(&variants[0]);
            return fill(key, pick, defs, owner, name, depth + 1);
        }
    }
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
    {
        return first.clone();
    }
    if let Some(value) = schema.get("const") {
        return value.clone();
    }
    let kind = match schema.get("type") {
        Some(Value::String(t)) => t.as_str(),
        Some(Value::Array(types)) => types
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
            .unwrap_or("string"),
        _ => "string",
    };
    match kind {
        "integer" | "number" => json!(1),
        "boolean" => json!(false),
        "array" => json!([]),
        "object" => arguments(schema.as_object().unwrap_or(&Map::new()), owner, name),
        _ => match key {
            "owner" => json!(owner),
            "user" | "username" | "assignee" => json!("other"),
            "email" | "address" => json!("x@example.org"),
            "url" | "remote_url" => json!("https://example.invalid/x.git"),
            "path" | "file" | "old_path" => json!("README.md"),
            _ => json!("x"),
        },
    }
}
