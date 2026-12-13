//! The context of one tool call ([`ToolCall`]): the services, the authenticated actor, the session,
//! progress and log notifications to the client, cancellation, the deadline and the output budget, and
//! the pagination helper that fits a page of a list into the budget.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use cove_core::{Actor, Ctx, Cursor, Error, Page, PageRequest};
use rmcp::model::{ProgressNotificationParam, ProgressToken};
use rmcp::{Peer, RoleServer};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::config::McpConfig;
use crate::error::ToolError;
use crate::output::{Listing, Truncation};
use crate::registry::{Budget, ToolSpec};
use crate::server::Mcp;
use crate::session::{LogLevel, Session};

/// The context of one tool call, handed to every tool handler. Cheap to clone.
#[derive(Clone)]
pub struct ToolCall {
    inner: Arc<Inner>,
}

struct Inner {
    ctx: Ctx,
    actor: Actor,
    spec: ToolSpec,
    session: Arc<Session>,
    peer: Option<Peer<RoleServer>>,
    progress_token: Option<ProgressToken>,
    cancel: CancellationToken,
    deadline: Instant,
    server: Mcp,
    target: Mutex<Option<String>>,
}

impl std::fmt::Debug for ToolCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolCall")
            .field("tool", &self.inner.spec.name)
            .field("actor", &self.inner.actor.reference())
            .finish_non_exhaustive()
    }
}

/// The parts of a call the server knows before the handler runs.
pub(crate) struct CallParts {
    pub(crate) ctx: Ctx,
    pub(crate) actor: Actor,
    pub(crate) spec: ToolSpec,
    pub(crate) session: Arc<Session>,
    pub(crate) peer: Option<Peer<RoleServer>>,
    pub(crate) progress_token: Option<ProgressToken>,
    pub(crate) cancel: CancellationToken,
    pub(crate) deadline: Instant,
    pub(crate) server: Mcp,
}

/// What a listing costs besides its items: the braces, the keys, a cursor and a truncation marker.
const LISTING_OVERHEAD: usize = 512;

/// How often [`ToolCall::page`] asks again for a smaller page before it settles for one item.
const PAGE_ATTEMPTS: usize = 3;

impl ToolCall {
    pub(crate) fn new(parts: CallParts) -> ToolCall {
        ToolCall {
            inner: Arc::new(Inner {
                ctx: parts.ctx,
                actor: parts.actor,
                spec: parts.spec,
                session: parts.session,
                peer: parts.peer,
                progress_token: parts.progress_token,
                cancel: parts.cancel,
                deadline: parts.deadline,
                server: parts.server,
                target: Mutex::new(None),
            }),
        }
    }

    /// The services.
    pub fn ctx(&self) -> &Ctx {
        &self.inner.ctx
    }

    /// Who calls: the actor the connection authenticated (a token, a user, the system for local
    /// administration, anonymous). Pass it to every service unchanged.
    pub fn actor(&self) -> &Actor {
        &self.inner.actor
    }

    /// The settings of the MCP server (public URL, limits).
    pub fn config(&self) -> &McpConfig {
        self.inner.server.config()
    }

    /// The server: its registry and the tools the connection may use (the discovery tools).
    pub(crate) fn server(&self) -> &Mcp {
        &self.inner.server
    }

    /// Declares what the call is about (`repository:42`, `user:alice`); the audit trail records it with the
    /// call. Optional: a tool that is not about one thing sets none. The last value set wins; it is cut to
    /// a short length.
    pub fn set_target(&self, target: impl Into<String>) {
        *self.inner.target.lock().unwrap_or_else(|e| e.into_inner()) = Some(target.into());
    }

    /// What the tool declared the call to be about.
    pub(crate) fn target(&self) -> Option<String> {
        self.inner
            .target
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The spec of the tool being called.
    pub fn spec(&self) -> &ToolSpec {
        &self.inner.spec
    }

    /// The output budget of the tool.
    pub fn budget(&self) -> Budget {
        self.inner.spec.budget
    }

    /// The session the call belongs to (enabled toolsets, the client).
    pub fn session(&self) -> &Session {
        &self.inner.session
    }

    /// When the call's time is up. Services see it too: the server runs the handler inside
    /// [`cove_core::deadline::with_deadline`].
    pub fn deadline(&self) -> Instant {
        self.inner.deadline
    }

    /// Whether the client has cancelled the call. Read-only tools are stopped at once on
    /// cancellation; tools that mutate run to the end of their unit of work and may check this between
    /// steps.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancel.is_cancelled()
    }

    /// Reports progress to the client, if it asked for progress (a `progressToken` in the request).
    /// `progress` must grow from call to call; `total` is the expected end when known.
    pub async fn progress(&self, progress: f64, total: Option<f64>, message: impl Into<String>) {
        let (Some(peer), Some(token)) = (&self.inner.peer, &self.inner.progress_token) else {
            return;
        };
        let mut param = ProgressNotificationParam::new(token.clone(), progress).with_message(message);
        if let Some(total) = total {
            param = param.with_total(total);
        }
        if let Err(error) = peer.notify_progress(param).await {
            tracing::debug!(%error, "cannot send a progress notification");
        }
    }

    /// Sends a log message to the client when it asked for messages of this level (`logging/setLevel`;
    /// `Warning` and above until it did). Never put secrets or user content into it.
    pub async fn log(&self, level: LogLevel, message: impl Into<String>) {
        if level < self.inner.session.log_level() {
            return;
        }
        if let Some(peer) = &self.inner.peer {
            crate::server::send_log(peer, level, message.into()).await;
        }
    }

    /// Tells the client that the tool list changed (after a toolset was enabled or disabled).
    pub async fn notify_tool_list_changed(&self) {
        if let Some(peer) = &self.inner.peer
            && let Err(error) = peer.notify_tool_list_changed().await
        {
            tracing::debug!(%error, "cannot send notifications/tools/list_changed");
        }
    }

    /// One page of a list, fitted into the tool's output budget.
    ///
    /// `fetch` calls the list service with a [`PageRequest`] (from `cursor` and `limit`, the tool's
    /// arguments); `item` turns each service item into the tool's item. When the page is larger than
    /// the budget, `fetch` is called once more with a smaller limit (from the same cursor), so the page's
    /// `next_cursor` continues right after the last item returned, and the listing is marked
    /// [`Truncation`]. At least one item is returned.
    ///
    /// # Errors
    /// The service's error.
    pub async fn page<S, T, F, Fut>(
        &self,
        cursor: Option<String>,
        limit: Option<u32>,
        fetch: F,
        item: impl Fn(S) -> T,
    ) -> Result<Listing<T>, ToolError>
    where
        F: Fn(PageRequest) -> Fut,
        Fut: Future<Output = Result<Page<S>, Error>>,
        T: Serialize,
    {
        let cursor = cursor.map(Cursor::from);
        let budget = self.budget().bytes().saturating_sub(LISTING_OVERHEAD).max(1);
        let page = fetch(PageRequest {
            cursor: cursor.clone(),
            limit,
        })
        .await?;
        let (mut items, mut next) = (
            page.items.into_iter().map(&item).collect::<Vec<T>>(),
            page.next_cursor,
        );
        let mut sizes = item_sizes(&items)?;
        if sizes.iter().sum::<usize>() <= budget {
            return Ok(listing(items, next, None));
        }
        // Ask again for as many items as fit, so the service's cursor continues right after them. When
        // the list changed in between and the smaller page still does not fit, shrink once more.
        for _ in 0..PAGE_ATTEMPTS {
            let wanted = fitting(&sizes, budget).max(1);
            let page = fetch(PageRequest {
                cursor: cursor.clone(),
                limit: Some(u32::try_from(wanted).unwrap_or(1)),
            })
            .await?;
            items = page.items.into_iter().map(&item).collect();
            next = page.next_cursor;
            sizes = item_sizes(&items)?;
            if wanted == 1 || sizes.iter().sum::<usize>() <= budget {
                break;
            }
        }
        Ok(listing(items, next, Some(Truncation::page())))
    }
}

fn listing<T>(items: Vec<T>, next: Option<Cursor>, truncated: Option<Truncation>) -> Listing<T> {
    Listing {
        items,
        next_cursor: next.map(|cursor| cursor.as_str().to_owned()),
        truncated,
    }
}

/// The serialized size of each item (plus its comma).
fn item_sizes<T: Serialize>(items: &[T]) -> Result<Vec<usize>, ToolError> {
    items
        .iter()
        .map(|item| {
            serde_json::to_vec(item)
                .map(|bytes| bytes.len() + 1)
                .map_err(|error| {
                    tracing::error!(%error, "a list item does not serialize");
                    ToolError::internal()
                })
        })
        .collect()
}

/// How many of the first items fit into `budget`.
fn fitting(sizes: &[usize], budget: usize) -> usize {
    let mut total = 0;
    sizes
        .iter()
        .take_while(|size| {
            total += **size;
            total <= budget
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitting_counts_the_first_items_within_the_budget() {
        assert_eq!(fitting(&[10, 10, 10], 25), 2);
        assert_eq!(fitting(&[10, 10, 10], 30), 3);
        assert_eq!(fitting(&[40, 1], 30), 0);
        assert_eq!(fitting(&[], 30), 0);
    }
}
