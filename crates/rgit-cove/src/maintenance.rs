//! The periodic maintenance of an instance: the purges the services provide for "a job" until the job
//! runner of M06 exists. A task of the server runs [`run_once`] every `maintenance.interval_secs` (first
//! run one interval after the start, so start-up stays fast; 0 switches it off). No child processes.
//!
//! What it calls, with `Actor::System`:
//!
//! | Purge | Removes |
//! |---|---|
//! | [`cove_core::sessions::purge_ended_sessions`] | expired and idle sessions |
//! | [`cove_core::users::purge_deleted_accounts`] | accounts whose deletion grace period is over |
//! | [`cove_core::audit::purge_tool_calls`] | tool calls older than `audit_retention_days` |
//! | [`cove_core::security_log::purge_security_log`] | security log entries older than `audit_retention_days` |
//! | [`cove_core::oauth::purge_unused_clients`] | dynamically registered clients nobody used |
//! | [`cove_core::twofa::purge_expired`] | expired pending sign-ins and ceremonies |
//! | [`cove_core::repos::purge_trash`] | deleted repositories whose trash period is over |
//!
//! A failing purge is logged and does not stop the others.

use std::time::Duration;

use cove_core::{Actor, Ctx};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// What one run removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Sessions that had ended.
    pub sessions: u64,
    /// Accounts deleted after their grace period.
    pub accounts: u64,
    /// Tool calls past their retention.
    pub tool_calls: u64,
    /// Security log entries past their retention.
    pub security_log: u64,
    /// Unused dynamically registered clients.
    pub clients: u64,
    /// Failed purges (logged).
    pub failures: u32,
}

fn counted<T>(name: &str, result: Result<T, cove_core::Error>, failures: &mut u32) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            *failures += 1;
            tracing::warn!(purge = name, %error, "maintenance purge failed");
            None
        }
    }
}

/// Runs every purge once.
pub async fn run_once(ctx: &Ctx) -> Report {
    let system = Actor::System;
    let mut report = Report::default();
    let f = &mut report.failures;
    let sessions = counted(
        "sessions",
        cove_core::sessions::purge_ended_sessions(ctx, &system).await,
        f,
    );
    let accounts = counted(
        "accounts",
        cove_core::users::purge_deleted_accounts(ctx, &system).await,
        f,
    );
    let tool_calls = counted(
        "tool_calls",
        cove_core::audit::purge_tool_calls(ctx, &system).await,
        f,
    );
    let security = counted(
        "security_log",
        cove_core::security_log::purge_security_log(ctx, &system).await,
        f,
    );
    let clients = counted("clients", cove_core::oauth::purge_unused_clients(ctx).await, f);
    counted(
        "trash",
        cove_core::repos::purge_trash(ctx, &system, None).await,
        f,
    );
    report.sessions = sessions.unwrap_or(0);
    report.accounts = accounts.map_or(0, |r| r.purged.len() as u64);
    report.tool_calls = tool_calls.unwrap_or(0);
    report.security_log = security.unwrap_or(0);
    report.clients = clients.unwrap_or(0);
    if report != Report::default() {
        tracing::info!(?report, "maintenance purges ran");
    }
    report
}

/// A running periodic task; stop it with [`Maintenance::stop`] (dropping it stops it too).
#[derive(Debug)]
pub struct Maintenance {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl Maintenance {
    /// Starts the task; `None` for an interval of 0.
    pub fn start(ctx: Ctx, interval: Duration) -> Option<Maintenance> {
        if interval.is_zero() {
            return None;
        }
        let (stop, mut stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = &mut stopped => return,
                    _ = ticker.tick() => { run_once(&ctx).await; }
                }
            }
        });
        Some(Maintenance {
            stop: Some(stop),
            task: Some(task),
        })
    }

    /// Stops the task and waits for a run in progress.
    pub async fn stop(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Maintenance {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
