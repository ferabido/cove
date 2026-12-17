//! Services of rgit-cove: every business rule as a command or query that takes an [`Actor`], checks
//! permissions, validates and returns structured data. The conventions are in docs/dev/services.md.
//!
//! ```text
//! pub async fn create_user(ctx: &Ctx, actor: &Actor, input: CreateUser) -> Result<User, Error>
//! pub async fn list_users(ctx: &Ctx, actor: &Actor, query: UserQuery, page: PageRequest)
//!     -> Result<Page<UserSummary>, Error>
//! ```
//!
//! - [`Ctx`]: the context of the services (store, repository storage, event bus, clock, instance
//!   parameters), built once at start.
//! - [`Actor`]: who acts (a user, a token with [`Scopes`], anonymous, the system).
//! - [`Error`]: typed codes, never texts; [`codes`] lists the stable detail codes.
//! - [`PageRequest`] and [`Page`]: cursor pagination of every list.
//! - [`events`]: typed domain events, delivered after the commit by the in-process [`EventBus`].
//! - [`deadline`]: the deadline of the request a service answers, handed to its library calls.
//! - Domains: [`notifications`], [`users`], [`sessions`], [`tokens`], [`oauth`], [`repos`], [`orgs`], [`teams`], [`issues`], [`twofa`]; the run-time instance settings in [`instance`].
//!
//! Interfaces (`cove-mcp`, `cove-transport`, later `cove-web` and `cove-api`) depend on this crate only.

#![recursion_limit = "512"]

pub mod activity;
pub mod actions;
mod actor;
pub mod archives;
pub mod attachments;
pub mod audit;
pub mod auth_sources;
pub mod backup;
pub mod client;
mod clock;
pub mod code;
pub mod code_write;
pub mod collaborators;
mod ctx;
pub mod deadline;
pub mod discovery;
pub mod doctor;
mod error;
pub mod events;
pub mod feed;
pub mod feeds;
pub mod follows;
pub mod git_auth;
pub mod git_http;
mod git_receive;
pub mod git_ssh;
pub mod hooks;
pub mod idempotency;
pub mod insights;
pub mod instance;
pub mod issues;
pub mod jobs;
pub mod languages;
pub mod last_commits;
pub mod limits;
pub mod mail;
pub mod maintenance;
pub mod mirrors;
pub mod notifications;
pub mod oauth;
pub mod orgs;
pub mod packages;
mod page;
pub mod projects;
pub mod protection;
pub mod pulls;
pub mod ratelimit;
pub mod releases;
pub mod repos;
pub mod search;
pub mod security_log;
pub mod sessions;
pub mod setup;
pub mod ssh_keys;
pub mod ssh_url;
pub mod stars;
pub mod statuses;
pub mod system;
pub mod teams;
pub mod templates;
#[cfg(feature = "test-support")]
pub mod testing;
pub mod text;
pub mod tokens;
pub mod topics;
pub mod twofa;
mod uow;
pub mod users;
pub mod wiki;

#[cfg(test)]
mod tests;

pub use actor::{
    Access, Actor, ActorRef, DeployKeyActor, Scope, ScopeCategory, ScopeError, Scopes, TokenActor, UserActor,
};
pub use clock::{Clock, ManualClock, SystemClock};
pub use cove_store::ids::{
    ApplicationId, AttachmentId, CommentId, CommitStatusId, DeliveryId, GrantId, IssueId, LabelId,
    MilestoneId, NotificationId, PackageBlobId, PackageFileId, PackageId, PackageVersionId, ProjectCardId,
    ProjectColumnId, ProjectId, ProtectionRuleId, ReleaseId, RepoId, ReviewCommentId, ReviewId,
    ReviewThreadId, SessionId, SshKeyId, TeamId, TimeEntryId, TimelineId, TokenId, UserId, WebhookId,
    ActionJobId, ActionRunId, ActionTaskId, ApplicationId, AttachmentId, CommentId, CommitStatusId,
    DeliveryId, GrantId, IssueId, LabelId, MilestoneId, NotificationId, ProjectCardId, ProjectColumnId,
    ProjectId, ProtectionRuleId, ReleaseId, RepoId, ReviewCommentId, ReviewId, ReviewThreadId, RunnerId,
    SessionId, SshKeyId, TeamId, TimeEntryId, TimelineId, TokenId, UserId, WebhookId,
};
pub use cove_store::{Id, Timestamp};
pub use ctx::{Ctx, CtxBuilder, CtxError, DEFAULT_INSTANCE_NAME, WeakCtx};
pub use error::{Error, FieldError, codes};
pub use events::{Event, EventBus, EventBusBuilder};
pub use page::{Cursor, Page, PageRequest};
