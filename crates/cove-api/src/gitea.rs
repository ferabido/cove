//! Gitea's API description (swagger 2.0), vendored at a pinned version.
//!
//! The file `gitea/swagger.v1.json` is `templates/swagger/v1_json.tmpl` of Gitea [`VERSION`] (MIT, licence
//! in `gitea/LICENSE`, see THIRD-PARTY-NOTICES.md) with its two template placeholders (the application
//! version and the sub-URL) replaced and the JSON re-indented. It is the reference of the contract check
//! and the source of the operation descriptions the generated OpenAPI document copies.

use std::sync::OnceLock;

use serde_json::Value;

/// The Gitea release the description comes from.
pub const VERSION: &str = "1.24.5";

/// The text of the description.
pub const SWAGGER_JSON: &str = include_str!("../gitea/swagger.v1.json");

/// The parsed description.
pub fn swagger() -> &'static Value {
    static PARSED: OnceLock<Value> = OnceLock::new();
    PARSED.get_or_init(|| {
        serde_json::from_str(SWAGGER_JSON).unwrap_or_else(|error| panic!("gitea/swagger.v1.json: {error}"))
    })
}

/// The operation `method` (lowercase) of `path` in the description.
pub fn operation(method: &str, path: &str) -> Option<&'static Value> {
    swagger().get("paths")?.get(path)?.get(method)
}
