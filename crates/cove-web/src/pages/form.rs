//! Reading a posted form: the fields as a list, since checkboxes and multi-selects repeat a name.

/// The fields of a form body.
#[derive(Default)]
pub(crate) struct Fields(Vec<(String, String)>);

impl Fields {
    /// Parses an urlencoded body; `None` when it is not one.
    pub(crate) fn parse(body: &[u8]) -> Option<Fields> {
        serde_urlencoded::from_bytes(body).ok().map(Fields)
    }

    /// The first value of `name`, trimmed; empty when absent.
    pub(crate) fn get(&self, name: &str) -> &str {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map_or("", |(_, value)| value.trim())
    }

    /// The first value of `name` with its spaces, for secrets and free text.
    pub(crate) fn raw(&self, name: &str) -> &str {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map_or("", |(_, value)| value.as_str())
    }

    /// A checkbox: on when sent as `1` or `on`.
    pub(crate) fn on(&self, name: &str) -> bool {
        self.0
            .iter()
            .any(|(key, value)| key == name && (value == "1" || value == "on"))
    }

    /// Every value of `name`.
    pub(crate) fn all(&self, name: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.trim())
            .collect()
    }
}

/// The largest form body the settings pages accept.
pub(crate) const MAX_BODY_BYTES: usize = 32 * 1024;

/// Entries per page of the settings lists.
const PAGE_SIZE: u32 = 50;

/// The request for the list page at `cursor` (the first one when empty or unknown).
pub(crate) fn page_request(cursor: &str) -> cove_core::PageRequest {
    use cove_core::{Cursor, PageRequest};
    match cursor.parse::<Cursor>() {
        Ok(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(PAGE_SIZE),
        _ => PageRequest::first().with_limit(PAGE_SIZE),
    }
}

/// `base?cursor=...` for the next page of a list.
pub(crate) fn next_link(base: &str, cursor: Option<cove_core::Cursor>) -> Option<String> {
    cursor.map(|cursor| {
        let query = serde_urlencoded::to_string([("cursor", cursor.as_str())]).unwrap_or_default();
        format!("{base}?{query}")
    })
}

/// The query of a list page with a notice: `?saved=1` and a cursor.
#[derive(Default, serde::Deserialize)]
pub(crate) struct ListQuery {
    #[serde(default)]
    pub(crate) saved: String,
    #[serde(default)]
    pub(crate) cursor: String,
}
