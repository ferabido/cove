//! The typed ids of the entities, in one place.
//!
//! The markers live here rather than next to each table so that `cove-core` can name the id of an entity
//! before its table exists (an access token's repository restriction names repositories before M03). Add
//! the marker and the alias of a new entity here when its table arrives.

use crate::Id;

/// Marker of the `users` table.
pub enum UserMarker {}
/// The id of a user.
pub type UserId = Id<UserMarker>;

/// Marker of the access tokens (E04.2).
pub enum TokenMarker {}
/// The id of an access token.
pub type TokenId = Id<TokenMarker>;

/// Marker of the SSH public keys (table `ssh_keys`, migration 0035): user keys and, later, deploy keys.
pub enum SshKeyMarker {}
/// The id of an SSH key.
pub type SshKeyId = Id<SshKeyMarker>;

/// Marker of the signing keys (table `signing_keys`, migration 0150).
pub enum SigningKeyMarker {}
/// The id of a signing key.
pub type SigningKeyId = Id<SigningKeyMarker>;

/// Marker of the repositories (table `repositories`, migration 0004).
pub enum RepoMarker {}
/// The id of a repository.
pub type RepoId = Id<RepoMarker>;

/// Marker of the teams of organizations (table `teams`, migration 0012).
pub enum TeamMarker {}
/// The id of a team.
pub type TeamId = Id<TeamMarker>;

/// Marker of the issues and pull requests (table `issues`, migration 0015).
pub enum IssueMarker {}
/// The id of an issue (or pull request). Inside a repository it also has a number.
pub type IssueId = Id<IssueMarker>;

/// Marker of the timeline entries of issues (table `issue_timeline`, migration 0015).
pub enum TimelineMarker {}
/// The id of an entry of an issue's timeline.
pub type TimelineId = Id<TimelineMarker>;
/// The id of a comment: a comment is an entry of the timeline of kind `comment`.
pub type CommentId = TimelineId;

/// Marker of the labels of a repository (table `labels`, migration 0018).
pub enum LabelMarker {}
/// The id of a label.
pub type LabelId = Id<LabelMarker>;

/// Marker of the milestones of a repository (table `milestones`, migration 0018).
pub enum MilestoneMarker {}
/// The id of a milestone.
pub type MilestoneId = Id<MilestoneMarker>;
/// Marker of the browser sessions (table `sessions`, migration 0020).
pub enum SessionMarker {}
/// The id of a browser session (not its secret value, which is never stored).
pub type SessionId = Id<SessionMarker>;

/// Marker of the OAuth applications (table `oauth_applications`, migration 0024).
pub enum ApplicationMarker {}
/// The id of an OAuth application (not its public `client_id`).
pub type ApplicationId = Id<ApplicationMarker>;

/// Marker of the OAuth grants (table `oauth_grants`, migration 0024).
pub enum GrantMarker {}
/// The id of an OAuth grant: what a user consented to for an application.
pub type GrantId = Id<GrantMarker>;

/// Marker of the tracked times of issues (table `issue_tracked_times`, migration 0043).
pub enum TimeEntryMarker {}
/// The id of an entry of tracked time.
pub type TimeEntryId = Id<TimeEntryMarker>;

/// Marker of the projects (table `projects`, migration 0044).
pub enum ProjectMarker {}
/// The id of a project.
pub type ProjectId = Id<ProjectMarker>;

/// Marker of the columns of projects (table `project_columns`, migration 0044).
pub enum ProjectColumnMarker {}
/// The id of a column of a project.
pub type ProjectColumnId = Id<ProjectColumnMarker>;

/// Marker of the cards of projects (table `project_cards`, migration 0045).
pub enum ProjectCardMarker {}
/// The id of a card of a project.
pub type ProjectCardId = Id<ProjectCardMarker>;

/// Marker of the notification inbox entries (table `notifications`, migration 0050).
pub enum NotificationMarker {}
/// The id of an entry of a user's notification inbox.
pub type NotificationId = Id<NotificationMarker>;

/// Marker of the reviews of pull requests (table `pull_reviews`, migration 0072).
pub enum ReviewMarker {}
/// The id of a review of a pull request.
pub type ReviewId = Id<ReviewMarker>;

/// Marker of the inline comment threads of pull requests (table `pull_review_threads`, migration 0073).
pub enum ReviewThreadMarker {}
/// The id of a thread of inline comments.
pub type ReviewThreadId = Id<ReviewThreadMarker>;

/// Marker of the inline comments of pull requests (table `pull_review_comments`, migration 0073).
pub enum ReviewCommentMarker {}
/// The id of an inline comment.
pub type ReviewCommentId = Id<ReviewCommentMarker>;

/// Marker of the webhooks (table `webhooks`, migration 0084).
pub enum WebhookMarker {}
/// The id of a webhook.
pub type WebhookId = Id<WebhookMarker>;

/// Marker of the deliveries of webhooks (table `webhook_deliveries`, migration 0084).
pub enum DeliveryMarker {}
/// The id of a webhook delivery.
pub type DeliveryId = Id<DeliveryMarker>;

/// Marker of the commit statuses (table `commit_statuses`, migration 0085).
pub enum CommitStatusMarker {}
/// The id of a commit status.
pub type CommitStatusId = Id<CommitStatusMarker>;

/// Marker of the protection rules of branches and tags (table `ref_protection_rules`, migration 0086).
pub enum ProtectionRuleMarker {}
/// The id of a protection rule.
pub type ProtectionRuleId = Id<ProtectionRuleMarker>;

/// Marker of the releases (table `releases`, migration 0110).
pub enum ReleaseMarker {}
/// The id of a release.
pub type ReleaseId = Id<ReleaseMarker>;

/// Marker of the attachments (table `attachments`, migration 0111).
pub enum AttachmentMarker {}
/// The id of an attachment: a file of a release, an issue or a comment.
pub type AttachmentId = Id<AttachmentMarker>;

/// Marker of the packages (table `packages`, migration 0145).
pub enum PackageMarker {}
/// The id of a package (an owner's name of a type: a container image, a generic package).
pub type PackageId = Id<PackageMarker>;

/// Marker of the versions of packages (table `package_versions`, migration 0145).
pub enum PackageVersionMarker {}
/// The id of a version of a package.
pub type PackageVersionId = Id<PackageVersionMarker>;

/// Marker of the files of package versions (table `package_files`, migration 0145).
pub enum PackageFileMarker {}
/// The id of a file of a package version.
pub type PackageFileId = Id<PackageFileMarker>;

/// Marker of the blobs of packages (table `package_blobs`, migration 0145).
pub enum PackageBlobMarker {}
/// The id of a blob: the content a package file points to, shared by equal content.
pub type PackageBlobId = Id<PackageBlobMarker>;
/// Marker of the Actions runners (table `action_runners`, migration 0140).
pub enum RunnerMarker {}
/// The id of an Actions runner.
pub type RunnerId = Id<RunnerMarker>;

/// Marker of the Actions runs (table `action_runs`, migration 0141).
pub enum ActionRunMarker {}
/// The id of an Actions run (not its number inside the repository).
pub type ActionRunId = Id<ActionRunMarker>;

/// Marker of the Actions jobs (table `action_jobs`, migration 0141).
pub enum ActionJobMarker {}
/// The id of an Actions job.
pub type ActionJobId = Id<ActionJobMarker>;

/// Marker of the Actions tasks (table `action_tasks`, migration 0142). The id is the `task id` of the
/// runner protocol.
pub enum ActionTaskMarker {}
/// The id of an Actions task.
pub type ActionTaskId = Id<ActionTaskMarker>;
/// Marker of the migrations from other forges (table `forge_migrations`, migration 0155).
pub enum ForgeMigrationMarker {}
/// The id of a migration from another forge.
pub type ForgeMigrationId = Id<ForgeMigrationMarker>;
