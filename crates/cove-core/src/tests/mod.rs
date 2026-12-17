//! Tests of the services against temporary databases.

mod account_deletion;
mod actions_admin;
mod actions_events;
mod actions_results;
mod actions_runners;
mod actions_runs;
mod actions_secrets;
mod actions_workflows;
mod activity;
mod admin_surface;
mod archives;
mod attachments;
mod audit;
mod auth_sources;
mod bootstrap;
mod code;
mod code_diff;
mod code_history;
mod code_index;
mod code_search;
mod code_write;
mod collaborators;
mod commit_authors;
mod commit_refs;
mod deploy_keys;
mod discovery;
mod events;
mod feed;
mod feeds;
mod forks;
mod forks_pulls;
mod forks_sync;
mod fuzz;
mod fuzz_parsers;
mod git_auth;
mod hooks;
mod insights;
mod instance;
mod invalidation;
mod issue_history;
mod issue_queries;
mod issue_references;
mod issues;
mod issues_extras;
mod issues_organize;
mod issues_planning;
mod jobs;
mod languages;
mod last_commits;
mod mail_accounts;
mod mail_notifications;
mod mcp_oauth;
mod notifications;
mod oauth;
mod oidc;
mod operations;
mod orgs;
mod package_formats;
mod packages;
mod passwords;
mod profile;
mod projects;
mod protection;
mod pulls;
mod pulls_auto_merge;
mod pulls_codeowners;
mod pulls_conflicts;
mod pulls_draft;
mod pulls_maintainer;
mod pulls_marks;
mod pulls_merge;
mod pulls_pick;
mod pulls_reviews;
mod pulls_suggestions;
mod pulls_update_branch;
mod registration;
mod releases;
mod repos;
mod repos_access;
mod repos_features;
mod repos_settings;
mod reverse_proxy;
mod search;
mod security_log;
mod sessions;
mod setup;
mod signing;
mod social;
mod ssh_keys;
mod ssh_throttle;
mod stars;
mod statuses;
mod system;
mod teams;
mod templates;
mod tokens;
mod transfers;
mod twofa;
mod users;
mod watching;
mod wiki;

use std::sync::Arc;

use cove_store::{Store, StoreOptions, Timestamp};
use tempfile::TempDir;

use crate::users::PasswordParams;
use crate::{Ctx, EventBus, ManualClock};

/// The time the manual clock of a test context starts at: 2026-12-13T12:00:00Z.
pub(crate) const T0: Timestamp = Timestamp::from_unix_millis(1_797_163_200_000);

/// Cheap hashing parameters for tests (64 KiB, one pass); the defaults are tested once on their own.
pub(crate) const TEST_PARAMS: PasswordParams = PasswordParams {
    memory_kib: 64,
    iterations: 1,
    parallelism: 1,
};

/// A context on a store in a new temporary directory, with a manual clock at [`T0`] and [`TEST_PARAMS`].
pub(crate) struct TestCtx {
    pub ctx: Ctx,
    pub store: Store,
    pub clock: Arc<ManualClock>,
    _dir: TempDir,
}

impl TestCtx {
    pub async fn new() -> Self {
        Self::with_events(EventBus::default()).await
    }

    pub async fn with_events(events: EventBus) -> Self {
        Self::build(events, None).await
    }

    /// With a fetcher of client metadata documents and an event bus.
    pub async fn with_fetcher_and_events(
        fetcher: Arc<dyn crate::oauth::ClientMetadataFetcher>,
        events: EventBus,
    ) -> Self {
        Self::build(events, Some(fetcher)).await
    }

    /// With mail switched on (the jobs are queued, nothing delivers them).
    pub async fn with_events_and_mail(events: EventBus) -> Self {
        let mail = crate::mail::MailPolicy {
            enabled: true,
            ..Default::default()
        };
        Self::build_with(events, None, mail, None, None, None).await
    }

    /// With an HTTP client for authentication sources.
    pub async fn with_external_http(http: Arc<dyn crate::auth_sources::ExternalHttp>) -> Self {
        Self::build_with(
            EventBus::default(),
            None,
            crate::mail::MailPolicy::default(),
            Some(http),
            None,
            None,
        )
        .await
    }

    /// With a sender of webhook requests and an event bus.
    pub async fn with_webhook_sender(events: EventBus, sender: Arc<dyn crate::hooks::WebhookSender>) -> Self {
        Self::build_with(
            events,
            None,
            crate::mail::MailPolicy::default(),
            None,
            Some(sender),
            None,
        )
        .await
    }

    /// With the policies of attachments and of the archive cache (limits, a small cache).
    pub async fn with_file_policies(
        events: EventBus,
        attachments: crate::attachments::AttachmentPolicy,
        archives: crate::archives::ArchivePolicy,
    ) -> Self {
        Self::build_with(
            events,
            None,
            crate::mail::MailPolicy::default(),
            None,
            None,
            Some((attachments, archives)),
        )
        .await
    }

    async fn build(events: EventBus, fetcher: Option<Arc<dyn crate::oauth::ClientMetadataFetcher>>) -> Self {
        Self::build_with(
            events,
            fetcher,
            crate::mail::MailPolicy::default(),
            None,
            None,
            None,
        )
        .await
    }

    async fn build_with(
        events: EventBus,
        fetcher: Option<Arc<dyn crate::oauth::ClientMetadataFetcher>>,
        mail: crate::mail::MailPolicy,
        http: Option<Arc<dyn crate::auth_sources::ExternalHttp>>,
        sender: Option<Arc<dyn crate::hooks::WebhookSender>>,
        files: Option<(
            crate::attachments::AttachmentPolicy,
            crate::archives::ArchivePolicy,
        )>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(StoreOptions::in_dir(dir.path())).await.unwrap();
        let clock = Arc::new(ManualClock::new(T0));
        let mut builder = Ctx::builder(store.clone())
            .events(events)
            .clock(clock.clone())
            .initial_password_params(TEST_PARAMS)
            .mail(mail);
        if let Some(fetcher) = fetcher {
            builder = builder.client_metadata_fetcher(fetcher);
        }
        if let Some(http) = http {
            builder = builder.external_http(http);
        }
        if let Some(sender) = sender {
            builder = builder.webhook_sender(sender);
        }
        if let Some((attachments, archives)) = files {
            builder = builder.attachment_policy(attachments).archive_policy(archives);
        }
        let ctx = builder.build().await.unwrap();
        Self {
            ctx,
            store,
            clock,
            _dir: dir,
        }
    }
}
