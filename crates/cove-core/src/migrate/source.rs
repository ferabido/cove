//! The source of a migration: what the runner needs from a forge, and the helpers the implementations share.
//!
//! A source answers one **page** at a time (pages count from 1; a page shorter than [`Source::page_size`] is
//! the last one) so the runner can save its position and resume. Items are numbered as the source numbers
//! them; the runner decides what to do when a number is in use.

use serde_json::Value;

use super::model::{
    SrcAsset, SrcComment, SrcItem, SrcLabel, SrcMilestone, SrcPull, SrcRelease, SrcRepo, SrcUser,
};
use crate::auth_sources::BoxFuture;
use cove_store::Timestamp;

/// Why a source did not answer.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SrcError {
    /// The address is not allowed (the guard).
    #[error("the address is not allowed")]
    Refused,
    /// The server could not be reached.
    #[error("the source cannot be reached: {0}")]
    Unreachable(String),
    /// The token is wrong or missing, or the project is private.
    #[error("the source refused the login")]
    LoginRefused,
    /// No such project or page.
    #[error("not found at the source")]
    NotFound,
    /// The rate limit is used up and resets after this long.
    #[error("rate limited by the source for {0:?}")]
    RateLimited(std::time::Duration),
    /// Any other failure; a short text without credentials.
    #[error("{0}")]
    Failed(String),
}

/// The source's kinds of numbered items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    /// An issue.
    Issue,
    /// A pull request.
    Pull,
}

/// A forge to copy from.
pub trait Source: Send + Sync {
    /// Items per page; a shorter page is the last one.
    fn page_size(&self) -> usize;
    /// Whether the source has pull requests at all (Gogs has none).
    fn has_pulls(&self) -> bool {
        true
    }
    /// The project.
    fn repository(&self) -> BoxFuture<'_, Result<SrcRepo, SrcError>>;
    /// Labels.
    fn labels(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcLabel>, SrcError>>;
    /// Milestones, open and closed.
    fn milestones(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcMilestone>, SrcError>>;
    /// Issues (no pull requests), open and closed, oldest first.
    fn issues(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcItem>, SrcError>>;
    /// Pull requests, open, closed and merged, oldest first.
    fn pulls(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcPull>, SrcError>>;
    /// The comments of an issue or pull request, oldest first.
    fn comments(
        &self,
        kind: ItemKind,
        number: i64,
        page: u32,
    ) -> BoxFuture<'_, Result<Vec<SrcComment>, SrcError>>;
    /// Releases.
    fn releases(&self, page: u32) -> BoxFuture<'_, Result<Vec<SrcRelease>, SrcError>>;
    /// The content of a release file, at most `max_bytes`.
    fn asset(&self, asset: &SrcAsset, max_bytes: usize) -> BoxFuture<'_, Result<Vec<u8>, SrcError>>;
}

pub(crate) fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

pub(crate) fn flag(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn int(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

/// An id that is a number or a string at the source, as text.
pub(crate) fn id_text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

pub(crate) fn time(v: &Value, key: &str) -> Option<Timestamp> {
    let text = v.get(key)?.as_str()?;
    text.parse().ok().or_else(|| {
        // A date without a time (GitLab due dates).
        format!("{text}T00:00:00Z").parse().ok()
    })
}

/// A user object with the login under `login_key`.
pub(crate) fn user(v: Option<&Value>, login_key: &str, name_key: &str) -> Option<SrcUser> {
    let v = v?;
    let login = text(v, login_key);
    if login.is_empty() {
        return None;
    }
    Some(SrcUser {
        login,
        name: text(v, name_key),
        email: text(v, "email"),
    })
}

pub(crate) fn users(v: Option<&Value>, login_key: &str, name_key: &str) -> Vec<SrcUser> {
    v.and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|u| user(Some(u), login_key, name_key))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn array(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}
