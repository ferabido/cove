//! Query parameters and bodies of requests, parsed the lenient way Gitea's clients expect.

use axum::extract::FromRequestParts;
use http::request::Parts;
use serde::de::DeserializeOwned;

use crate::error::{ApiError, ApiResult};

/// The query string as ordered pairs; repeated names are kept.
#[derive(Clone, Debug, Default)]
pub(crate) struct Params(pub(crate) Vec<(String, String)>);

impl<S: Send + Sync> FromRequestParts<S> for Params {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        match parts.uri.query() {
            None | Some("") => Ok(Params::default()),
            Some(query) => serde_urlencoded::from_str(query)
                .map(Params)
                .map_err(|_| ApiError::bad_request("the query string is malformed")),
        }
    }
}

impl Params {
    /// The first non-empty value of `name`.
    pub(crate) fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, value)| key == name && !value.is_empty())
            .map(|(_, value)| value.as_str())
    }

    /// A boolean (`true`/`false`, `1`/`0`).
    pub(crate) fn flag(&self, name: &str) -> ApiResult<Option<bool>> {
        match self.get(name) {
            None => Ok(None),
            Some("true" | "1" | "True" | "TRUE") => Ok(Some(true)),
            Some("false" | "0" | "False" | "FALSE") => Ok(Some(false)),
            Some(_) => Err(ApiError::bad_request(format!("{name}: not a boolean"))),
        }
    }

    /// A number.
    pub(crate) fn number(&self, name: &str) -> ApiResult<Option<i64>> {
        match self.get(name) {
            None => Ok(None),
            Some(text) => text
                .parse()
                .map(Some)
                .map_err(|_| ApiError::bad_request(format!("{name}: not a number"))),
        }
    }
}

/// Parses a JSON body; an empty body is the `Default` of the type (every field optional). A `null` field is
/// as good as an absent one: Go clients (`tea`, the Gitea SDK) write `null` for every empty list and
/// optional value.
pub(crate) fn json_body<T: DeserializeOwned>(body: &[u8]) -> ApiResult<T> {
    let invalid = |error: serde_json::Error| ApiError::bad_request(format!("invalid body: {error}"));
    let mut value: serde_json::Value = if body.iter().all(u8::is_ascii_whitespace) {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_slice(body).map_err(invalid)?
    };
    if let serde_json::Value::Object(fields) = &mut value {
        fields.retain(|_, field| !field.is_null());
    }
    serde_json::from_value(value).map_err(invalid)
}
