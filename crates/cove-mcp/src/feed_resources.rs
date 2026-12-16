//! Resource subscriptions for the event feed (E03.13): `cove-feed://{owner}/{repo}` (a repository),
//! `cove-feed://{owner}/{repo}/issues/{n}` and `cove-feed://{owner}/{repo}/pulls/{n}`.
//!
//! A client that subscribes receives `notifications/resources/updated` with the URI whenever an event about
//! it is committed. The notification says only that something changed; reading the resource returns the
//! feed entries after the optional `?cursor=` (the same answer as the tool `get_event_feed`), so a client
//! that follows a cursor sees every entry once. Permission is checked when subscribing and when reading;
//! notifications carry no content. Pure translation: the services decide who may read what.

use std::collections::HashMap;
use std::sync::Mutex;

use cove_core::feed::{self, ReadFeed, ThreadKind};
use cove_core::issues::{self, IssueKind, IssueRef};
use cove_core::repos::{self, RepoRef};
use cove_core::{Actor, Ctx, Cursor, Error, RepoId};
use rmcp::ErrorData;
use rmcp::model::{ReadResourceResult, ResourceContents, ResourceTemplate};
use serde_json::json;

use crate::resources::error;

/// The URI scheme.
pub const SCHEME: &str = "cove-feed://";
/// The URI template of the subscribable resources.
pub const TEMPLATE: &str = "cove-feed://{owner}/{repo}{/kind,number}{?cursor}";

/// The template, for `resources/templates/list`.
pub(crate) fn template() -> ResourceTemplate {
    ResourceTemplate::new(TEMPLATE, "repository-events")
        .with_title("Events of a repository, issue or pull request")
        .with_description(
            "The event feed of a repository (cove-feed://{owner}/{repo}), an issue (.../issues/{n}) or a pull \
request (.../pulls/{n}). Subscribe to be told when something happens; read it for the entries after ?cursor= \
(next_cursor continues). Each entry is returned once.",
        )
}

/// What a URI names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    owner: String,
    name: String,
    thread: Option<(ThreadKind, i64)>,
    cursor: Option<String>,
}

/// Reads a `cove-feed://` URI; `None` when it is none.
pub(crate) fn parse(uri: &str) -> Option<Result<Target, ErrorData>> {
    let rest = uri.strip_prefix(SCHEME)?;
    Some(parse_rest(rest))
}

fn bad() -> ErrorData {
    ErrorData::invalid_params("The feed URI is invalid.", None)
}

fn parse_rest(rest: &str) -> Result<Target, ErrorData> {
    let (path, query) = rest.split_once('?').map_or((rest, None), |(p, q)| (p, Some(q)));
    let cursor = query.and_then(|q| {
        q.split('&')
            .find_map(|pair| pair.strip_prefix("cursor=").map(str::to_owned))
    });
    let parts: Vec<&str> = path.split('/').collect();
    let (owner, name, thread) = match parts.as_slice() {
        [owner, name] => (owner, name, None),
        [owner, name, kind, number] => {
            let kind = match *kind {
                "issues" => ThreadKind::Issue,
                "pulls" => ThreadKind::PullRequest,
                _ => return Err(bad()),
            };
            let number: i64 = number.parse().map_err(|_| bad())?;
            (owner, name, Some((kind, number)))
        }
        _ => return Err(bad()),
    };
    if owner.is_empty() || name.is_empty() {
        return Err(bad());
    }
    Ok(Target {
        owner: (*owner).to_owned(),
        name: (*name).to_owned(),
        thread,
        cursor,
    })
}

impl Target {
    fn repo(&self) -> RepoRef {
        RepoRef::name(self.owner.clone(), self.name.clone())
    }

    /// Checks that the actor may read what the URI names; returns the repository.
    pub(crate) async fn check(&self, ctx: &Ctx, actor: &Actor) -> Result<RepoId, Error> {
        let repository = repos::get_repository(ctx, actor, self.repo()).await?;
        if let Some((kind, number)) = self.thread {
            let issue =
                issues::get_issue(ctx, actor, IssueRef::new(RepoRef::Id(repository.id), number)).await?;
            let found = match issue.kind {
                IssueKind::Issue => ThreadKind::Issue,
                _ => ThreadKind::PullRequest,
            };
            if found != kind {
                return Err(Error::NotFound);
            }
        }
        Ok(repository.id)
    }

    pub(crate) fn thread_number(&self) -> Option<i64> {
        self.thread.map(|(_, number)| number)
    }
}

/// `resources/read` of a feed URI.
pub(crate) async fn read(
    ctx: &Ctx,
    actor: &Actor,
    uri: &str,
    target: &Target,
) -> Result<ReadResourceResult, ErrorData> {
    target.check(ctx, actor).await.map_err(|e| error(&e))?;
    let batch = feed::list_events(
        ctx,
        actor,
        ReadFeed {
            cursor: target.cursor.clone().map(Cursor::from),
            repository: Some(target.repo()),
            thread: target.thread,
            ..ReadFeed::default()
        },
    )
    .await
    .map_err(|e| error(&e))?;
    let body = json!({
        "items": batch.items.iter().map(|item| json!({
            "seq": item.seq,
            "kind": item.kind,
            "at": item.at.to_string(),
            "thread_kind": item.thread.map(|t| t.kind.as_str()),
            "thread": item.thread.map(|t| t.number),
            "actor": item.actor.user.as_ref().map(|u| u.name.clone()),
            "event": item.event,
        })).collect::<Vec<_>>(),
        "next_cursor": batch.cursor.as_str(),
        "has_more": batch.has_more,
    });
    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(body.to_string(), uri.to_owned()).with_mime_type("application/json"),
    ]))
}

/// The subscriptions of one session: URI to repository and thread.
#[derive(Debug, Default)]
pub struct Subscriptions {
    map: Mutex<HashMap<String, (RepoId, Option<i64>)>>,
    watching: std::sync::atomic::AtomicBool,
}

impl Subscriptions {
    /// Adds a subscription; the URI is stored without its query.
    pub(crate) fn add(&self, uri: &str, repo: RepoId, thread: Option<i64>) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.to_owned(), (repo, thread));
    }

    /// Removes one; whether it was there.
    pub(crate) fn remove(&self, uri: &str) -> bool {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(uri)
            .is_some()
    }

    /// Whether the watcher task is to be started now (once per session).
    pub(crate) fn start_watching(&self) -> bool {
        !self.watching.swap(true, std::sync::atomic::Ordering::SeqCst)
    }

    /// Every subscribed URI.
    pub(crate) fn all(&self) -> Vec<String> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// The URIs an event touches.
    pub(crate) fn matching(&self, repo: RepoId, thread: Option<i64>) -> Vec<String> {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, (r, t))| *r == repo && (t.is_none() || *t == thread))
            .map(|(uri, _)| uri.clone())
            .collect()
    }
}
