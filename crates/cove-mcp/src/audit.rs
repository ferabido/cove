//! The hook of the audit trail (E03.9): every tool call is recorded after it ended, with its actor, tool,
//! target, outcome, duration and redacted arguments (`cove_core::audit`). Recording is a best effort in a
//! task of its own: it neither delays the answer nor fails the call, and a failure is logged as a warning.

use std::time::{Duration, Instant};

use cove_core::audit::{self, ToolCallRecord};
use cove_core::{Actor, ActorRef, Ctx};
use serde_json::{Map, Value};

use crate::call::ToolCall;

/// The record of one call in progress. [`Trail::finish`] writes it with the outcome; dropped without that
/// (the whole request was cancelled and its future dropped) it records the outcome `cancelled`.
pub(crate) struct Trail {
    ctx: Ctx,
    actor: ActorRef,
    tool: String,
    arguments: Map<String, Value>,
    secret_fields: Vec<String>,
    started: Instant,
    call: Option<ToolCall>,
    done: bool,
}

impl Trail {
    pub(crate) fn start(
        ctx: &Ctx,
        actor: &Actor,
        tool: &str,
        arguments: Option<&Map<String, Value>>,
        secret_fields: &[String],
        call: Option<ToolCall>,
    ) -> Trail {
        Trail {
            ctx: ctx.clone(),
            actor: actor.reference(),
            tool: tool.to_owned(),
            arguments: arguments.cloned().unwrap_or_default(),
            secret_fields: secret_fields.to_vec(),
            started: Instant::now(),
            call,
            done: false,
        }
    }

    /// Records the call with its outcome (`ok` or an error code).
    pub(crate) fn finish(mut self, outcome: &str) {
        self.done = true;
        self.record(outcome);
    }

    fn record(&mut self, outcome: &str) {
        let record = ToolCallRecord {
            actor: self.actor,
            tool: std::mem::take(&mut self.tool),
            target: self.call.as_ref().and_then(ToolCall::target),
            outcome: outcome.to_owned(),
            duration: self.started.elapsed().min(Duration::from_secs(u32::MAX.into())),
            arguments: std::mem::take(&mut self.arguments),
            secret_fields: std::mem::take(&mut self.secret_fields),
        };
        let ctx = self.ctx.clone();
        let write = async move {
            let tool = record.tool.clone();
            if let Err(error) = audit::record_tool_call(&ctx, &Actor::System, record).await {
                tracing::warn!(%error, tool, "cannot record a tool call in the audit trail");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(write);
            }
            Err(_) => tracing::warn!("no runtime to record a tool call in the audit trail"),
        }
    }
}

impl Drop for Trail {
    fn drop(&mut self) {
        if !self.done {
            self.record("cancelled");
        }
    }
}
