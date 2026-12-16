//! The contract check of the REST API: responses are validated against the schemas of Gitea's API
//! description (swagger 2.0), and the operations are counted.
//!
//! A [`Contract`] holds the description. A test makes requests to the server, passes each exchange to
//! [`Contract::check`] and at the end reads [`Contract::exercised`], the operations of the description it
//! covered.
//!
//! What is checked for an exchange of the operation `(method, path template)`:
//!
//! - the operation exists in the description;
//! - a request body that is JSON validates against the `in: body` schema;
//! - a success status (2xx) is one the operation documents (or is listed in the extra statuses of the
//!   case); an error status (4xx, 5xx) need not be documented, but its body must be Gitea's error form,
//!   `{"message": string, "url": string}`;
//! - the body of a documented response validates against its schema (the case may name another schema).
//!
//! Schema rules: `type`, `format: date-time`, `items`, `properties` (a property the schema does not
//! declare is an error: the description is the contract, so a misspelt or invented field is caught),
//! `required`, `additionalProperties`, `allOf` and `enum`. `null` is accepted for any value (Gitea writes
//! null for absent pointers).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// What a test says about one exchange beyond the description.
#[derive(Clone, Debug, Default)]
pub struct Case {
    /// Success statuses accepted although the description does not document them.
    pub extra_statuses: Vec<u16>,
    /// A schema to validate the response body against instead of the documented one.
    pub schema: Option<Value>,
}

/// The description and what was exercised.
#[derive(Debug)]
pub struct Contract {
    swagger: Value,
    exercised: BTreeSet<(String, String)>,
    /// Statuses seen per operation.
    statuses: BTreeMap<(String, String), BTreeSet<u16>>,
    problems: Vec<String>,
}

/// An operation of the description.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct OperationRef {
    /// Lowercase method.
    pub method: String,
    /// Path template.
    pub path: String,
    /// The operation id.
    pub operation_id: String,
}

impl Contract {
    /// A check against `swagger` (the parsed description).
    pub fn new(swagger: Value) -> Self {
        Self {
            swagger,
            exercised: BTreeSet::new(),
            statuses: BTreeMap::new(),
            problems: Vec::new(),
        }
    }

    /// Every operation of the description, sorted by path and method.
    pub fn all_operations(&self) -> Vec<OperationRef> {
        let mut list = Vec::new();
        if let Some(paths) = self.swagger["paths"].as_object() {
            for (path, methods) in paths {
                for (method, operation) in methods.as_object().into_iter().flatten() {
                    if !matches!(
                        method.as_str(),
                        "get" | "put" | "post" | "delete" | "patch" | "head" | "options"
                    ) {
                        continue;
                    }
                    list.push(OperationRef {
                        method: method.clone(),
                        path: path.clone(),
                        operation_id: operation["operationId"].as_str().unwrap_or("").to_owned(),
                    });
                }
            }
        }
        list
    }

    /// The operations an exchange was checked for.
    pub fn exercised(&self) -> &BTreeSet<(String, String)> {
        &self.exercised
    }

    /// Statuses seen for an operation.
    pub fn statuses_of(&self, method: &str, path: &str) -> Vec<u16> {
        self.statuses
            .get(&(method.to_owned(), path.to_owned()))
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    /// The problems found so far.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Panics listing every problem found.
    #[track_caller]
    pub fn assert_clean(&self) {
        assert!(
            self.problems.is_empty(),
            "the contract check found {} problem(s):\n{}",
            self.problems.len(),
            self.problems.join("\n")
        );
    }

    /// Checks one exchange (see the module documentation). `body` is the response body.
    pub fn check(
        &mut self,
        method: &str,
        template: &str,
        request: Option<&Value>,
        status: u16,
        body: &[u8],
        case: &Case,
    ) {
        let method = method.to_ascii_lowercase();
        let label = format!("{} {template} -> {status}", method.to_uppercase());
        self.exercised.insert((method.clone(), template.to_owned()));
        self.statuses
            .entry((method.clone(), template.to_owned()))
            .or_default()
            .insert(status);
        let Some(operation) = self.swagger["paths"][template][method.as_str()]
            .as_object()
            .cloned()
        else {
            self.problems
                .push(format!("{label}: the operation is not in the description"));
            return;
        };
        let operation = Value::Object(operation);
        if let Some(request) = request {
            let schema = operation["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["in"] == "body")
                .map(|p| p["schema"].clone());
            match schema {
                Some(schema) => {
                    for error in self.validate(&schema, request, "request") {
                        self.problems.push(format!("{label}: request body: {error}"));
                    }
                }
                None => self.problems.push(format!(
                    "{label}: the operation takes no body but the test sent one"
                )),
            }
        }
        if status >= 400 {
            match serde_json::from_slice::<Value>(body) {
                Ok(error)
                    if error["message"].is_string()
                        && error["url"].is_string()
                        && error.as_object().is_some_and(|o| o.len() == 2) => {}
                _ => self.problems.push(format!(
                    "{label}: an error answers {{\"message\", \"url\"}}, got {}",
                    snippet(body)
                )),
            }
            return;
        }
        let documented = operation["responses"].get(status.to_string());
        let Some(response) = documented else {
            if !case.extra_statuses.contains(&status)
                && !operation["responses"]
                    .as_object()
                    .is_some_and(|r| r.contains_key("default"))
            {
                self.problems
                    .push(format!("{label}: the status is not documented for the operation"));
                return;
            }
            // An accepted deviation: validate against the schema of the first documented success.
            let schema = case.schema.clone().or_else(|| {
                operation["responses"]
                    .as_object()?
                    .iter()
                    .find(|(code, _)| code.starts_with('2'))
                    .and_then(|(_, r)| self.response_schema(r))
            });
            self.validate_body(&label, schema.as_ref(), body);
            return;
        };
        let schema = case.schema.clone().or_else(|| self.response_schema(response));
        self.validate_body(&label, schema.as_ref(), body);
    }

    fn response_schema(&self, response: &Value) -> Option<Value> {
        let resolved = match response["$ref"].as_str() {
            Some(target) => {
                let name = target.strip_prefix("#/responses/")?;
                self.swagger["responses"].get(name)?.clone()
            }
            None => response.clone(),
        };
        resolved.get("schema").cloned()
    }

    fn validate_body(&mut self, label: &str, schema: Option<&Value>, body: &[u8]) {
        let Some(schema) = schema else {
            return;
        };
        // A file download (`type: file`) has no JSON to validate.
        if schema["type"] == "file" {
            return;
        }
        match serde_json::from_slice::<Value>(body) {
            Ok(value) => {
                for error in self.validate(schema, &value, "$") {
                    self.problems.push(format!("{label}: {error}"));
                }
            }
            Err(error) => self.problems.push(format!(
                "{label}: the body is not JSON ({error}): {}",
                snippet(body)
            )),
        }
    }

    /// The errors of `value` against `schema`, each with the path of the value.
    pub fn validate(&self, schema: &Value, value: &Value, at: &str) -> Vec<String> {
        let mut errors = Vec::new();
        self.validate_into(schema, value, at, &mut errors, 0);
        errors
    }

    fn validate_into(&self, schema: &Value, value: &Value, at: &str, errors: &mut Vec<String>, depth: usize) {
        if depth > 40 {
            errors.push(format!("{at}: the schema is nested too deeply"));
            return;
        }
        if let Some(target) = schema["$ref"].as_str() {
            match target
                .strip_prefix("#/definitions/")
                .and_then(|name| self.swagger["definitions"].get(name))
            {
                Some(resolved) => self.validate_into(resolved, value, at, errors, depth + 1),
                None => errors.push(format!("{at}: the description has no {target}")),
            }
            return;
        }
        if value.is_null() {
            return;
        }
        if let Some(parts) = schema["allOf"].as_array() {
            for part in parts {
                self.validate_into(part, value, at, errors, depth + 1);
            }
        }
        if let Some(allowed) = schema["enum"].as_array()
            && !allowed.contains(value)
        {
            errors.push(format!("{at}: {value} is not one of {allowed:?}"));
        }
        let declared = schema["type"].as_str().or_else(|| {
            if schema["properties"].is_object() {
                Some("object")
            } else if schema["items"].is_object() {
                Some("array")
            } else {
                None
            }
        });
        match declared {
            Some("object") => {
                let Some(map) = value.as_object() else {
                    errors.push(format!("{at}: expected an object, got {}", kind(value)));
                    return;
                };
                if let Some(required) = schema["required"].as_array() {
                    for name in required.iter().filter_map(Value::as_str) {
                        if !map.contains_key(name) {
                            errors.push(format!("{at}: the required property {name} is missing"));
                        }
                    }
                }
                let properties = schema["properties"].as_object();
                for (name, inner) in map {
                    let path = format!("{at}.{name}");
                    match properties.and_then(|p| p.get(name)) {
                        Some(property) => self.validate_into(property, inner, &path, errors, depth + 1),
                        None => match &schema["additionalProperties"] {
                            Value::Object(_) => self.validate_into(
                                &schema["additionalProperties"],
                                inner,
                                &path,
                                errors,
                                depth + 1,
                            ),
                            _ if properties.is_some() => {
                                errors.push(format!("{path}: a property the description does not declare"));
                            }
                            _ => {}
                        },
                    }
                }
            }
            Some("array") => {
                let Some(items) = value.as_array() else {
                    errors.push(format!("{at}: expected an array, got {}", kind(value)));
                    return;
                };
                if schema["items"].is_object() {
                    for (n, item) in items.iter().enumerate() {
                        self.validate_into(&schema["items"], item, &format!("{at}[{n}]"), errors, depth + 1);
                    }
                }
            }
            Some("string") => match value.as_str() {
                None => errors.push(format!("{at}: expected a string, got {}", kind(value))),
                Some(text) => {
                    if schema["format"] == "date-time" && !is_rfc3339(text) {
                        errors.push(format!("{at}: {text:?} is not an RFC 3339 date-time"));
                    }
                }
            },
            Some("integer") if !(value.is_i64() || value.is_u64()) => {
                errors.push(format!("{at}: expected an integer, got {}", kind(value)));
            }
            Some("number") if !value.is_number() => {
                errors.push(format!("{at}: expected a number, got {}", kind(value)));
            }
            Some("boolean") if !value.is_boolean() => {
                errors.push(format!("{at}: expected a boolean, got {}", kind(value)));
            }
            _ => {}
        }
    }
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn snippet(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    text.chars().take(300).collect()
}

/// `2026-12-16T12:00:00Z`, `2026-12-16T12:00:00.123+01:00`.
pub fn is_rfc3339(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 20 {
        return false;
    }
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let fixed = |i: usize, c: u8| bytes.get(i) == Some(&c);
    let shape = (0..4).all(digit)
        && fixed(4, b'-')
        && (5..7).all(digit)
        && fixed(7, b'-')
        && (8..10).all(digit)
        && (fixed(10, b'T') || fixed(10, b't'))
        && (11..13).all(digit)
        && fixed(13, b':')
        && (14..16).all(digit)
        && fixed(16, b':')
        && (17..19).all(digit);
    if !shape {
        return false;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return false;
        }
        rest = &fraction[digits..];
    }
    match rest {
        "Z" | "z" => true,
        offset => {
            let b = offset.as_bytes();
            b.len() == 6
                && (b[0] == b'+' || b[0] == b'-')
                && b[1].is_ascii_digit()
                && b[2].is_ascii_digit()
                && b[3] == b':'
                && b[4].is_ascii_digit()
                && b[5].is_ascii_digit()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn contract() -> Contract {
        Contract::new(json!({
            "paths": {
                "/thing": {"get": {"operationId": "getThing", "responses": {
                    "200": {"$ref": "#/responses/Thing"}, "404": {"$ref": "#/responses/notFound"}}}},
            },
            "responses": {"Thing": {"schema": {"$ref": "#/definitions/Thing"}}, "notFound": {}},
            "definitions": {"Thing": {"type": "object", "properties": {
                "id": {"type": "integer"}, "at": {"type": "string", "format": "date-time"},
                "tags": {"type": "array", "items": {"type": "string"}}}}},
        }))
    }

    #[test]
    fn a_conforming_response_passes() {
        let mut c = contract();
        let body = br#"{"id": 1, "at": "2026-12-16T12:00:00Z", "tags": ["a"]}"#;
        c.check("GET", "/thing", None, 200, body, &Case::default());
        c.assert_clean();
        assert!(c.exercised().contains(&("get".to_owned(), "/thing".to_owned())));
    }

    #[test]
    fn deviations_are_found() {
        let mut c = contract();
        let body = br#"{"id": "x", "at": "yesterday", "extra": 1, "tags": [1]}"#;
        c.check("GET", "/thing", None, 200, body, &Case::default());
        let text = c.problems().join("\n");
        for needle in ["$.id", "$.at", "$.extra", "$.tags[0]"] {
            assert!(text.contains(needle), "{needle} in\n{text}");
        }
    }

    #[test]
    fn statuses_and_errors_are_checked() {
        let mut c = contract();
        c.check("GET", "/thing", None, 201, b"{}", &Case::default());
        c.check(
            "GET",
            "/thing",
            None,
            404,
            br#"{"message":"m","url":"u"}"#,
            &Case::default(),
        );
        c.check("GET", "/thing", None, 404, br#"{"error":"m"}"#, &Case::default());
        c.check("GET", "/other", None, 200, b"{}", &Case::default());
        assert_eq!(c.problems().len(), 3, "{:#?}", c.problems());
    }

    #[test]
    fn date_times() {
        for ok in [
            "2026-12-16T12:00:00Z",
            "2026-12-16T12:00:00.5+01:00",
            "2026-12-16T12:00:00-05:30",
        ] {
            assert!(is_rfc3339(ok), "{ok}");
        }
        for bad in [
            "2026-12-16",
            "2026-12-16T12:00:00",
            "2026-12-16 12:00:00Z",
            "2026-12-16T12:00:00+0100",
        ] {
            assert!(!is_rfc3339(bad), "{bad}");
        }
    }
}
