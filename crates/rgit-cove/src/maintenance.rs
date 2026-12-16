//! The periodic maintenance of an instance: the purges the services provide. The scheduler of `cove-jobs`
//! queues the job [`JOB_NAME`] every `maintenance.interval_secs` (first run one interval after the first
//! start, so start-up stays fast; 0 switches it off; the last run is persisted, so a restart does not run
//! it twice) and its handler calls [`run_once`]. See [`crate::jobs`]. No child processes.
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
//! | [`cove_core::mail::purge_mail_tokens`] | expired and used verification and reset links |
//! | [`cove_core::twofa::purge_expired`] | expired pending sign-ins and ceremonies |
//! | [`cove_core::auth_sources::purge_login_states`] | started external sign-ins nobody finished |
//! | [`cove_core::feed::purge`] | event feed entries older than their retention (30 days) |
//! | [`cove_core::activity::purge`] | activity stream entries older than their retention (400 days) |
//! | [`cove_core::repos::purge_trash`] | deleted repositories whose trash period is over |
//!
//! A failing purge is logged and does not stop the others.

use cove_core::{Actor, Ctx};

/// The name of the job the scheduler queues for the purges.
pub const JOB_NAME: &str = "maintenance.purge";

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
    /// Mail links (verification, password reset) that are over.
    pub mail_tokens: u64,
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
    let mail_tokens = counted(
        "mail_tokens",
        cove_core::mail::purge_mail_tokens(ctx, &system).await,
        f,
    );
    counted(
        "login_states",
        cove_core::auth_sources::purge_login_states(ctx, &system).await,
        f,
    );
    counted(
        "trash",
        cove_core::repos::purge_trash(ctx, &system, None).await,
        f,
    );
    // Old entries of the event feed (E03.13); the count is not reported.
    let _ = counted("event_feed", cove_core::feed::purge(ctx).await, f);
    // Old actions of the activity stream (E17.5); the count is not reported.
    let _ = counted("activity", cove_core::activity::purge(ctx).await, f);
    report.sessions = sessions.unwrap_or(0);
    report.accounts = accounts.map_or(0, |r| r.purged.len() as u64);
    report.tool_calls = tool_calls.unwrap_or(0);
    report.security_log = security.unwrap_or(0);
    report.clients = clients.unwrap_or(0);
    report.mail_tokens = mail_tokens.unwrap_or(0);
    if report != Report::default() {
        tracing::info!(?report, "maintenance purges ran");
    }
    report
}
