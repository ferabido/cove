//! The audit trail of tool calls (E03.9), the base of the audit log (M31): who called which tool on what,
//! with which outcome, when and for how long, and the arguments with their secrets removed.
//!
//! - [`record_tool_call`] is internal (`System` only): the interfaces call it after each tool call, as a
//!   best effort that never fails the call.
//! - [`list_tool_calls`] is for administrators and `System`.
//! - [`purge_tool_calls`] removes the entries older than the instance's `audit_retention_days`
//!   ([`instance`](crate::instance)); a job calls it (M06).
//!
//! Nothing secret is ever stored: [`redact_arguments`] replaces the value of every field whose name says
//! it holds a secret (password, token, key, ...) or that the tool declared secret, cuts long strings and
//! lists, and drops arguments that stay large.

use std::time::Duration;

use cove_store::Timestamp;
use cove_store::audit::{self as store, ListToolCalls, NewToolCall, ToolCallRow};
use cove_store::ids::{TokenId, UserId};
use serde_json::{Map, Value};

use crate::actor::{Access, Actor, ActorRef};
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::instance::administer;
use crate::page::{Cursor, Page, PageRequest};

/// What replaces a secret value.
pub const REDACTED: &str = "[redacted]";

/// The most characters of a string argument that are kept.
pub const STRING_MAX_CHARS: usize = 256;

/// The most elements of an array argument that are kept.
const ARRAY_MAX_ITEMS: usize = 20;

/// How deep arguments are kept; deeper values are replaced by a marker.
const DEPTH_MAX: usize = 6;

/// The most bytes of redacted arguments that are stored; larger ones are replaced by a marker.
pub const ARGUMENTS_MAX_BYTES: usize = 8 * 1024;

/// The longest tool name and target that are stored, in characters.
const LABEL_MAX_CHARS: usize = 200;

/// The list name inside the cursors of [`list_tool_calls`].
const TOOL_CALLS_LIST: &str = "tool_calls";

/// One tool call to record.
#[derive(Clone, Debug)]
pub struct ToolCallRecord {
    /// Who called.
    pub actor: ActorRef,
    /// The tool's name.
    pub tool: String,
    /// What the call is about, as the tool declared it (`repository:42`); `None` when it did not.
    pub target: Option<String>,
    /// `ok` or the error code of the result.
    pub outcome: String,
    /// How long the call took.
    pub duration: Duration,
    /// The arguments as the client sent them; redacted by [`redact_arguments`] before they are stored.
    pub arguments: Map<String, Value>,
    /// Names of fields the tool declares secret, in addition to the names [`is_secret_name`] recognizes.
    pub secret_fields: Vec<String>,
}

/// A tool call in the trail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCallEntry {
    /// The id; newer calls have larger ids.
    pub id: i64,
    /// When the call ended.
    pub at: Timestamp,
    /// Who called.
    pub actor: ActorRef,
    /// The tool's name.
    pub tool: String,
    /// What the call was about, if the tool said.
    pub target: Option<String>,
    /// `ok` or the error code.
    pub outcome: String,
    /// How long the call took, in milliseconds.
    pub duration_ms: u64,
    /// The redacted arguments.
    pub arguments: Map<String, Value>,
}

/// Which calls [`list_tool_calls`] returns; every field set narrows the list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolCallQuery {
    /// Only calls of this user, also through their tokens.
    pub user: Option<UserId>,
    /// Only this tool.
    pub tool: Option<String>,
    /// Only this outcome: `ok` or an error code.
    pub outcome: Option<String>,
    /// Only calls at or after this time.
    pub since: Option<Timestamp>,
    /// Only calls before this time.
    pub until: Option<Timestamp>,
}

/// Records a tool call. Internal: `System` only.
///
/// The arguments are redacted here; the caller passes them as received. A failure is the caller's to log,
/// it must not fail the tool call.
///
/// Errors: `Forbidden` for any actor but `System`; `Internal` when the database fails.
pub async fn record_tool_call(ctx: &Ctx, actor: &Actor, record: ToolCallRecord) -> Result<(), Error> {
    if !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    let arguments = redact_arguments(&record.arguments, &record.secret_fields);
    let arguments = serde_json::to_string(&arguments).map_err(|error| {
        tracing::error!(%error, "redacted arguments do not serialize");
        Error::Internal
    })?;
    let target = record
        .target
        .as_deref()
        .map(|target| cut(target, LABEL_MAX_CHARS));
    let tool = cut(&record.tool, LABEL_MAX_CHARS);
    let outcome = cut(&record.outcome, LABEL_MAX_CHARS);
    let (kind, user_id, token_id) = match record.actor {
        ActorRef::Anonymous => ("anonymous", None, None),
        ActorRef::System => ("system", None, None),
        ActorRef::User { user } => ("user", Some(user.get()), None),
        ActorRef::Token { user, token } => ("token", Some(user.get()), Some(token.get())),
        // The key id travels in the token column (no foreign key).
        ActorRef::DeployKey { key } => ("deploy_key", None, Some(key.get())),
    };
    let mut uow = ctx.write(actor).await?;
    let at = uow.now();
    store::insert(
        uow.tx(),
        &NewToolCall {
            at,
            actor_kind: kind,
            user_id,
            token_id,
            tool: &tool,
            target: target.as_deref(),
            outcome: &outcome,
            duration_ms: i64::try_from(record.duration.as_millis()).unwrap_or(i64::MAX),
            arguments: &arguments,
        },
    )
    .await?;
    uow.commit().await?;
    Ok(())
}

/// The tool calls of the trail, newest first, one page at a time. Administrators and `System` only.
///
/// Errors: `Unauthenticated`, `Forbidden` (also an administrator's token without `read:admin`); `Invalid`
/// on `cursor`, or on `since` and `until` when `since` is not before `until` (`out_of_range`).
pub async fn list_tool_calls(
    ctx: &Ctx,
    actor: &Actor,
    query: ToolCallQuery,
    page: PageRequest,
) -> Result<Page<ToolCallEntry>, Error> {
    administer(actor, Access::Read)?;
    let before: Option<i64> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TOOL_CALLS_LIST))
        .transpose()?;
    if let (Some(since), Some(until)) = (query.since, query.until) {
        let mut v = Validation::new();
        v.check(
            "until",
            if since < until {
                Ok(())
            } else {
                Err(codes::OUT_OF_RANGE)
            },
        );
        v.finish()?;
    }
    let limit = page.limit();
    let rows = store::list(
        ctx.store().reader(),
        &ListToolCalls {
            user_id: query.user.map(UserId::get),
            tool: query.tool.as_deref(),
            outcome: query.outcome.as_deref(),
            since: query.since,
            until: query.until,
            before_id: before,
            limit: limit + 1,
        },
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(TOOL_CALLS_LIST, &row.id),
        entry,
    ))
}

/// Deletes the entries older than the instance's `audit_retention_days`; with 0 days nothing is deleted.
/// Returns how many were deleted. Internal, for the purge job: `System` only.
///
/// Errors: `Forbidden` for any actor but `System`; `Internal` when the database fails.
pub async fn purge_tool_calls(ctx: &Ctx, actor: &Actor) -> Result<u64, Error> {
    if !matches!(actor, Actor::System) {
        return Err(Error::Forbidden);
    }
    let days = ctx.instance().audit_retention_days;
    if days == 0 {
        return Ok(0);
    }
    let Some(cutoff) = ctx
        .now()
        .checked_sub(Duration::from_secs(u64::from(days) * 24 * 60 * 60))
    else {
        return Ok(0);
    };
    let mut uow = ctx.write(actor).await?;
    let deleted = store::purge_before(uow.tx(), cutoff).await?;
    uow.commit().await?;
    Ok(deleted)
}

fn entry(row: ToolCallRow) -> ToolCallEntry {
    let actor = match (row.actor_kind.as_str(), row.user_id, row.token_id) {
        ("user", Some(user), _) => ActorRef::User {
            user: UserId::new(user),
        },
        ("token", Some(user), Some(token)) => ActorRef::Token {
            user: UserId::new(user),
            token: TokenId::new(token),
        },
        ("deploy_key", _, Some(key)) => ActorRef::DeployKey {
            key: cove_store::ids::SshKeyId::new(key),
        },
        ("system", ..) => ActorRef::System,
        _ => ActorRef::Anonymous,
    };
    let arguments = match serde_json::from_str(&row.arguments) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    };
    ToolCallEntry {
        id: row.id,
        at: row.at,
        actor,
        tool: row.tool,
        target: row.target,
        outcome: row.outcome,
        duration_ms: u64::try_from(row.duration_ms).unwrap_or(0),
        arguments,
    }
}

/// Whether a field of this name holds a secret: its words (split at `_`, `-`, `.` and case changes) name
/// a password, token, key, credential and the like. Fields that only name such a thing (`token_id`,
/// `key_name`) are not secret. Errs on the side of redacting.
pub fn is_secret_name(name: &str) -> bool {
    let words = words(name);
    let last = words.last().map(String::as_str);
    if matches!(last, Some("id" | "ids" | "name" | "names" | "count" | "type")) {
        return false;
    }
    const FRAGMENTS: &[&str] = &[
        "password",
        "passphrase",
        "passwd",
        "secret",
        "credential",
        "authorization",
        "cookie",
        "apikey",
        "privatekey",
        "accesskey",
    ];
    const WORDS: &[&str] = &[
        "key", "keys", "token", "tokens", "auth", "otp", "totp", "pass", "pwd", "pin",
    ];
    let joined = words.concat();
    FRAGMENTS.iter().any(|fragment| joined.contains(fragment))
        || words.iter().any(|word| WORDS.contains(&word.as_str()))
}

/// The lowercase words of a field name.
fn words(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut previous_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            previous_lower = false;
            continue;
        }
        if c.is_uppercase() && previous_lower && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        previous_lower = c.is_lowercase() || c.is_ascii_digit();
        word.extend(c.to_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// The arguments of a call as they are stored: every value of a field whose name [`is_secret_name`] or
/// that is in `declared` (at any depth) replaced by `"[redacted]"`, strings cut to [`STRING_MAX_CHARS`]
/// characters, arrays to 20 items, nesting to 6 levels, and the whole to [`ARGUMENTS_MAX_BYTES`].
pub fn redact_arguments(arguments: &Map<String, Value>, declared: &[String]) -> Map<String, Value> {
    let mut redacted = redact_object(arguments, declared, 1);
    let size = serde_json::to_string(&redacted).map_or(usize::MAX, |text| text.len());
    if size > ARGUMENTS_MAX_BYTES {
        redacted = Map::new();
        redacted.insert(
            "_omitted".into(),
            Value::String("the arguments are too large".into()),
        );
    }
    redacted
}

fn redact_object(object: &Map<String, Value>, declared: &[String], depth: usize) -> Map<String, Value> {
    object
        .iter()
        .map(|(name, value)| {
            let secret = is_secret_name(name) || declared.iter().any(|d| d == name);
            let value = if secret {
                Value::String(REDACTED.into())
            } else {
                redact_value(value, declared, depth)
            };
            (name.clone(), value)
        })
        .collect()
}

fn redact_value(value: &Value, declared: &[String], depth: usize) -> Value {
    match value {
        Value::String(text) => Value::String(cut(text, STRING_MAX_CHARS)),
        Value::Array(items) if depth >= DEPTH_MAX => Value::String(format!("[{} items]", items.len())),
        Value::Array(items) => {
            let mut kept: Vec<Value> = items
                .iter()
                .take(ARRAY_MAX_ITEMS)
                .map(|item| redact_value(item, declared, depth + 1))
                .collect();
            if items.len() > ARRAY_MAX_ITEMS {
                kept.push(Value::String(format!(
                    "[{} more items]",
                    items.len() - ARRAY_MAX_ITEMS
                )));
            }
            Value::Array(kept)
        }
        Value::Object(_) if depth >= DEPTH_MAX => Value::String("[nested]".into()),
        Value::Object(object) => Value::Object(redact_object(object, declared, depth + 1)),
        other => other.clone(),
    }
}

/// `text` cut to `max` characters, with a marker saying how long it was.
fn cut(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let mut kept: String = text.chars().take(max).collect();
    kept.push_str(&format!("...[{count} characters]"));
    kept
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn secret_names_are_recognized_by_their_words() {
        for name in [
            "password",
            "new_password",
            "currentPassword",
            "token",
            "api_key",
            "apiKey",
            "private-key",
            "client_secret",
            "Authorization",
            "ssh_key",
            "passphrase",
            "otp",
        ] {
            assert!(is_secret_name(name), "{name}");
        }
        for name in [
            "name",
            "user",
            "token_id",
            "token_name",
            "key_name",
            "repository",
            "monkey",
            "limit",
            "cursor",
            "description",
        ] {
            assert!(!is_secret_name(name), "{name}");
        }
    }

    #[test]
    fn redaction_replaces_secrets_at_any_depth_and_cuts_long_values() {
        let long = "x".repeat(1000);
        let arguments = json!({
            "name": "alice",
            "password": "hunter2",
            "nested": { "token": "cove_abc", "inner": [ { "api_key": "k" }, "fine" ] },
            "custom": "declared secret",
            "long": long,
            "many": (0..30).collect::<Vec<_>>(),
        });
        let Value::Object(arguments) = arguments else {
            unreachable!()
        };
        let redacted = redact_arguments(&arguments, &["custom".to_owned()]);
        let text = serde_json::to_string(&redacted).unwrap();
        for secret in ["hunter2", "cove_abc", "declared secret", "\"k\""] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert_eq!(redacted["name"], "alice");
        assert_eq!(redacted["password"], REDACTED);
        assert_eq!(redacted["nested"]["token"], REDACTED);
        assert_eq!(redacted["nested"]["inner"][0]["api_key"], REDACTED);
        assert_eq!(redacted["nested"]["inner"][1], "fine");
        assert_eq!(redacted["custom"], REDACTED);
        assert!(redacted["long"].as_str().unwrap().len() < 300);
        assert_eq!(redacted["many"].as_array().unwrap().len(), ARRAY_MAX_ITEMS + 1);
    }

    #[test]
    fn huge_arguments_are_dropped() {
        let mut arguments = Map::new();
        for i in 0..100 {
            arguments.insert(format!("field{i}"), Value::String("y".repeat(200)));
        }
        let redacted = redact_arguments(&arguments, &[]);
        assert_eq!(redacted.len(), 1);
        assert!(redacted.contains_key("_omitted"));
    }
}
