//! The API description generated from the registry, and a small viewer.
//!
//! The document is Swagger 2.0, Gitea's dialect, so the tools that read Gitea's description read this one:
//! it contains the operations the router serves, each copied from the vendored description of Gitea
//! ([`crate::gitea`]) with the definitions and responses they refer to. An operation is in the document
//! because it is in the registry; the contract check (`tests/contract.rs`) tests that the answers keep what
//! the document promises.
//!
//! The viewer at `/api/swagger` is a page without scripts: operations by tag, with their parameters and
//! responses. It sets its own content security policy (styles inline, nothing else).

use std::collections::BTreeSet;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use http::{HeaderValue, header};
use serde_json::{Map, Value, json};

use crate::registry::operations;
use crate::{API_PREFIX, Api, gitea};

/// The document as JSON, for an instance at `base_url`.
pub fn document_value(base_url: &str) -> Value {
    let gitea = gitea::swagger();
    let mut paths = Map::new();
    let mut definitions = BTreeSet::new();
    let mut responses = BTreeSet::new();
    for op in operations() {
        let Some(operation) = gitea::operation(op.method, op.path) else {
            continue;
        };
        collect_refs(operation, &mut definitions, &mut responses);
        paths
            .entry(op.path.to_owned())
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .into_iter()
            .for_each(|methods| {
                methods.insert(op.method.to_owned(), operation.clone());
            });
    }
    // The closure: definitions refer to definitions, responses to definitions.
    let mut response_defs = Map::new();
    let mut pending: Vec<String> = responses.iter().cloned().collect();
    while let Some(name) = pending.pop() {
        if let Some(response) = gitea["responses"].get(&name) {
            collect_refs(response, &mut definitions, &mut BTreeSet::new());
            response_defs.insert(name, response.clone());
        }
    }
    let mut definition_defs = Map::new();
    let mut queue: Vec<String> = definitions.iter().cloned().collect();
    let mut done = BTreeSet::new();
    while let Some(name) = queue.pop() {
        if !done.insert(name.clone()) {
            continue;
        }
        if let Some(definition) = gitea["definitions"].get(&name) {
            let mut inner = BTreeSet::new();
            collect_refs(definition, &mut inner, &mut BTreeSet::new());
            queue.extend(inner);
            definition_defs.insert(name, definition.clone());
        }
    }
    json!({
        "swagger": "2.0",
        "info": {
            "title": "ferabido-cove API",
            "description": format!(
                "The operations of Gitea's API that ferabido-cove implements, as described by Gitea {}. Generated from the code.",
                gitea::VERSION
            ),
            "license": {"name": "MIT", "url": "https://opensource.org/licenses/MIT"},
            "version": gitea::VERSION,
        },
        "basePath": API_PREFIX,
        "host": base_url.split("://").nth(1).unwrap_or(base_url).trim_end_matches('/'),
        "schemes": [base_url.split("://").next().unwrap_or("https")],
        "consumes": ["application/json"],
        "produces": ["application/json"],
        "securityDefinitions": {
            "TokenHeader": {"type": "apiKey", "name": "Authorization", "in": "header",
                "description": "`token <access token>` (Gitea's form) or `Bearer <access token>`"},
            "BasicAuth": {"type": "basic"},
            "AccessToken": {"type": "apiKey", "name": "access_token", "in": "query"},
            "CsrfToken": {"type": "apiKey", "name": "x-csrf-token", "in": "header",
                "description": "A browser session's CSRF token, needed with the session cookie on every request but GET"},
        },
        "security": [{"TokenHeader": []}, {"BasicAuth": []}, {"AccessToken": []}, {"CsrfToken": []}],
        "paths": paths,
        "definitions": definition_defs,
        "responses": response_defs,
    })
}

fn collect_refs(value: &Value, definitions: &mut BTreeSet<String>, responses: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if key == "$ref"
                    && let Some(target) = inner.as_str()
                {
                    if let Some(name) = target.strip_prefix("#/definitions/") {
                        definitions.insert(name.to_owned());
                    } else if let Some(name) = target.strip_prefix("#/responses/") {
                        responses.insert(name.to_owned());
                    }
                } else {
                    collect_refs(inner, definitions, responses);
                }
            }
        }
        Value::Array(items) => items
            .iter()
            .for_each(|item| collect_refs(item, definitions, responses)),
        _ => {}
    }
}

/// `GET /swagger.v1.json` and `GET /api/v1/swagger.json`.
pub(crate) async fn document(State(api): State<Api>) -> Response {
    let mut response = axum::Json(document_value(&api.base())).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// `GET /api/swagger`: the viewer.
pub(crate) async fn viewer(State(api): State<Api>) -> Response {
    let doc = document_value(&api.base());
    let mut by_tag: std::collections::BTreeMap<String, Vec<(String, String, &Value)>> = Default::default();
    if let Some(paths) = doc["paths"].as_object() {
        for (path, methods) in paths {
            for (method, operation) in methods.as_object().into_iter().flatten() {
                let tag = operation["tags"][0].as_str().unwrap_or("other").to_owned();
                by_tag
                    .entry(tag)
                    .or_default()
                    .push((path.clone(), method.to_uppercase(), operation));
            }
        }
    }
    let mut html = String::from(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>ferabido-cove API</title>\
         <style>body{font:15px/1.5 system-ui,sans-serif;margin:2rem auto;max-width:60rem;padding:0 1rem}\
         h2{margin-top:2rem;border-bottom:1px solid #ccc}code{background:#f2f2f2;padding:0 .25rem}\
         .m{display:inline-block;min-width:4.5rem;font-weight:700}table{border-collapse:collapse}\
         td,th{border:1px solid #ddd;padding:.1rem .5rem;text-align:left}details{margin:.4rem 0}</style></head><body>",
    );
    html.push_str(&format!(
        "<h1>ferabido-cove API</h1><p>The operations of Gitea's API ({}) this server implements, under <code>{}</code>. \
         The machine-readable description is <a href=\"{}/swagger.v1.json\">swagger.v1.json</a>.</p>",
        escape(gitea::VERSION),
        escape(API_PREFIX),
        escape(&api.base()),
    ));
    for (tag, operations) in &by_tag {
        html.push_str(&format!("<h2>{}</h2>", escape(tag)));
        for (path, method, operation) in operations {
            html.push_str(&format!(
                "<details><summary><span class=\"m\">{}</span><code>{}</code> {}</summary>",
                escape(method),
                escape(path),
                escape(operation["summary"].as_str().unwrap_or("")),
            ));
            if let Some(params) = operation["parameters"].as_array().filter(|p| !p.is_empty()) {
                html.push_str(
                    "<table><tr><th>parameter</th><th>in</th><th>type</th><th>description</th></tr>",
                );
                for param in params {
                    let kind = param["type"]
                        .as_str()
                        .or_else(|| {
                            param["schema"]["$ref"]
                                .as_str()
                                .and_then(|r| r.rsplit('/').next())
                        })
                        .unwrap_or("");
                    html.push_str(&format!(
                        "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                        escape(param["name"].as_str().unwrap_or("")),
                        escape(param["in"].as_str().unwrap_or("")),
                        escape(kind),
                        escape(param["description"].as_str().unwrap_or("")),
                    ));
                }
                html.push_str("</table>");
            }
            if let Some(responses) = operation["responses"].as_object() {
                html.push_str("<p>Responses: ");
                let list: Vec<String> = responses
                    .iter()
                    .map(|(status, response)| {
                        let name = response["$ref"]
                            .as_str()
                            .and_then(|r| r.rsplit('/').next())
                            .unwrap_or("");
                        format!("<code>{}</code> {}", escape(status), escape(name))
                    })
                    .collect();
                html.push_str(&list.join(", "));
                html.push_str("</p>");
            }
            html.push_str("</details>");
        }
    }
    html.push_str("</body></html>");
    let mut response = axum::response::Html(html).into_response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    response
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
