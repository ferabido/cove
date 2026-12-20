//! Domain events and the in-process event bus (E01.10).
//!
//! A command records its events in its unit of work while its transaction is open; they are delivered
//! only after the transaction has committed. A rolled-back or dropped unit of work discards them. There is
//! no external broker.
//!
//! Subscribers register once, at start, on an [`EventBusBuilder`] (the wiring in `ferabido-cove`'s `app.rs`),
//! and each chooses how it runs:
//!
//! | Delivery | Registered with | Runs | For |
//! |---|---|---|---|
//! | Inline | [`EventBusBuilder::inline`] | synchronously on the publisher's task, right after the commit, before the command returns | cheap work: counters, cache invalidation |
//! | Task | [`EventBusBuilder::task`] | on its own tokio task; the command does not wait | work that may take a while but may be lost on a crash |
//! | Job (M06) | not yet | on the job workers, persisted, with retries | work that must not be lost: webhooks, mail, statistics |
//!
//! **Seam for job workers (M06).** A durable subscriber will register a job kind instead of a closure.
//! `UnitOfWork::commit` (in `uow.rs`) will enqueue one job per event for it *inside the
//! transaction, before the commit* (an outbox): the job then exists exactly when the change committed, and
//! the workers deliver it with retries. Inline and task subscribers keep working as they do now.
//!
//! A subscriber's failure never reaches the publisher: an error or a panic is logged with the
//! subscriber's name and the event kind, and the other subscribers and later events are still delivered.

use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use cove_store::Timestamp;
use cove_store::ids::{
    CommentId, IssueId, LabelId, MilestoneId, PackageId, PackageVersionId, ProjectCardId, ProjectColumnId,
    ProjectId, ReleaseId, RepoId, SessionId, SshKeyId, TeamId, UserId,
};
use serde::Serialize;
use tokio::sync::Notify;

use crate::actor::ActorRef;
use crate::issues::{LockReason, Reaction, StateReason};
use crate::orgs::OrgVisibility;
use crate::repos::{Role, Visibility};

/// Something that happened and was committed. New kinds are added as their domains arrive.
///
/// Events are created only by the services of this crate: the payload structs cannot be built elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    /// A user account was created.
    UserCreated(UserCreated),
    /// A repository was created.
    RepositoryCreated(RepositoryCreated),
    /// A repository was forked (published next to [`Event::RepositoryCreated`] of the fork).
    RepositoryForked(RepositoryForked),
    /// A repository's name, description, website or default branch changed.
    RepositoryUpdated(RepositoryUpdated),
    /// A repository's visibility changed.
    RepositoryVisibilityChanged(RepositoryVisibilityChanged),
    /// A repository was archived (it is read-only now).
    RepositoryArchived(RepositoryArchiveState),
    /// A repository was taken out of the archive.
    RepositoryUnarchived(RepositoryArchiveState),
    /// A repository was deleted (its directory went to the trash).
    RepositoryDeleted(RepositoryDeleted),
    /// References of a repository were updated by a push (published by the git transport, M03).
    RepositoryPushed(RepositoryPushed),
    /// A user became a collaborator of a repository.
    CollaboratorAdded(CollaboratorAdded),
    /// A collaborator's role changed.
    CollaboratorChanged(CollaboratorChanged),
    /// A collaborator was removed, or left.
    CollaboratorRemoved(CollaboratorRemoved),
    /// A release was published (made public: created as no draft, or a draft was published).
    ReleasePublished(ReleaseChange),
    /// A release's title, notes, tag or flags changed (a draft that is saved, a published release that is
    /// edited, a file added or removed).
    ReleaseUpdated(ReleaseChange),
    /// A release was deleted.
    ReleaseDeleted(ReleaseChange),
    /// A page of a repository's wiki was created, changed, renamed or deleted, or the wiki was pushed to
    /// (E17.1).
    WikiChanged(WikiChange),
    /// A user starred a repository.
    RepositoryStarred(RepositoryStarred),
    /// A user took their star back.
    RepositoryUnstarred(RepositoryUnstarred),
    /// An organization was created.
    OrganizationCreated(OrganizationCreated),
    /// An organization's name, display name, description, website or visibility changed.
    OrganizationUpdated(OrganizationUpdated),
    /// An organization was deleted.
    OrganizationDeleted(OrganizationDeleted),
    /// A transfer of a repository to a new owner was started and waits for the new owner.
    RepositoryTransferStarted(RepositoryTransferRequest),
    /// The new owner declined a pending transfer.
    RepositoryTransferDeclined(RepositoryTransferRequest),
    /// A pending transfer was cancelled from the repository's side.
    RepositoryTransferCancelled(RepositoryTransferRequest),
    /// A repository has a new owner (a transfer was accepted, or happened at once).
    RepositoryTransferred(RepositoryTransferred),
    /// A team of an organization was created.
    TeamCreated(TeamChange),
    /// A team's name, description, role, units or reach changed.
    TeamUpdated(TeamUpdated),
    /// A team was deleted.
    TeamDeleted(TeamChange),
    /// A user was put into a team.
    TeamMemberAdded(TeamMemberChange),
    /// A user was taken out of a team, or left it.
    TeamMemberRemoved(TeamMemberChange),
    /// A repository was added to a team's list.
    TeamRepositoryAdded(TeamRepositoryChange),
    /// A repository was removed from a team's list.
    TeamRepositoryRemoved(TeamRepositoryChange),
    /// A user is no member of an organization any more (removed, left, or their last team went away):
    /// the cleanup hook of later features that keep per-member state outside the database transaction
    /// (see `cove_core::teams`, "Cleanup when a membership ends").
    OrganizationMemberRemoved(OrganizationMemberRemoved),
    /// A member made their membership of an organization public or concealed it.
    OrganizationMemberVisibilityChanged(OrganizationMemberVisibility),
    /// An issue was opened.
    IssueOpened(IssueChange),
    /// An issue's title or body was edited.
    IssueEdited(IssueEdited),
    /// The head branch of an open pull request moved (a push, a force push, or the branch was made again).
    PullRequestHeadMoved(PullRequestHeadMoved),
    /// A pull request was merged (by a merge service, or found merged after a push to its base).
    PullRequestMerged(PullRequestMerged),
    /// A review of a pull request was submitted (E11.9).
    PullReviewSubmitted(PullReviewSubmitted),
    /// A submitted review was dismissed, by a maintainer or because a push made it stale (E11.9).
    PullReviewDismissed(PullReviewChange),
    /// A review was requested from a user (or, for a team, from one of its members) (E11.10).
    PullReviewRequested(PullReviewRequest),
    /// A review request was taken back (E11.10).
    PullReviewRequestRemoved(PullReviewRequest),
    /// A comment was added to a thread of inline comments outside a review (E11.8).
    PullThreadReplied(PullThreadChange),
    /// A thread of inline comments was resolved (E11.8).
    PullThreadResolved(PullThreadChange),
    /// A resolved thread of inline comments was reopened (E11.8).
    PullThreadReopened(PullThreadChange),
    /// An issue was closed.
    IssueClosed(IssueClosed),
    /// A closed issue was reopened.
    IssueReopened(IssueChange),
    /// A comment was added to an issue.
    IssueCommentCreated(IssueCommentChange),
    /// A comment of an issue was edited.
    IssueCommentEdited(IssueCommentChange),
    /// A comment of an issue was deleted.
    IssueCommentDeleted(IssueCommentChange),
    /// An organization label was created (E10.21).
    OrganizationLabelCreated(OrganizationLabelChange),
    /// An organization label was changed.
    OrganizationLabelUpdated(OrganizationLabelChange),
    /// An organization label was deleted.
    OrganizationLabelDeleted(OrganizationLabelChange),
    /// A label was put on an issue.
    IssueLabelAdded(IssueLabelChange),
    /// A label was taken off an issue.
    IssueLabelRemoved(IssueLabelChange),
    /// An issue got another milestone, or none.
    IssueMilestoneChanged(IssueMilestoneChanged),
    /// A project was created (E21.1).
    ProjectCreated(ProjectChange),
    /// A project's title, description or state changed.
    ProjectUpdated(ProjectChange),
    /// A project was deleted with its columns and cards.
    ProjectDeleted(ProjectChange),
    /// A column was added to a project.
    ProjectColumnCreated(ProjectColumnChange),
    /// A column's title, colour, default flag or place changed.
    ProjectColumnUpdated(ProjectColumnChange),
    /// A column was deleted; its cards went to the default column.
    ProjectColumnDeleted(ProjectColumnChange),
    /// An issue was put on a project's board.
    ProjectCardAdded(ProjectCardChange),
    /// A card moved to another column or place.
    ProjectCardMoved(ProjectCardChange),
    /// A card was taken off a board.
    ProjectCardRemoved(ProjectCardChange),
    /// A user was assigned to an issue.
    IssueAssigned(IssueAssigneeChange),
    /// A user was taken off an issue.
    IssueUnassigned(IssueAssigneeChange),
    /// An issue was made to block another (E10.17); the event names the blocked issue.
    IssueDependencyAdded(IssueDependencyChange),
    /// A dependency between two issues was removed (E10.17).
    IssueDependencyRemoved(IssueDependencyChange),
    /// Time was tracked on an issue, by a stopwatch or by hand (E10.18).
    IssueTimeLogged(IssueTimeChange),
    /// An entry of tracked time was deleted (E10.18).
    IssueTimeDeleted(IssueTimeChange),
    /// The estimate of an issue changed (E10.18).
    IssueEstimateChanged(IssueTimeChange),
    /// An issue was pinned.
    IssuePinned(IssueChange),
    /// An issue was unpinned.
    IssueUnpinned(IssueChange),
    /// The conversation of an issue was locked (or the reason changed).
    IssueLocked(IssueLockChange),
    /// The conversation of an issue was unlocked.
    IssueUnlocked(IssueChange),
    /// The due date of an issue was set, changed or removed.
    IssueDueDateChanged(IssueDueChange),
    /// A user reacted to an issue or a comment.
    IssueReactionAdded(IssueReactionChange),
    /// A user took a reaction back.
    IssueReactionRemoved(IssueReactionChange),
    /// A user was mentioned (`@name`) in an issue or a comment for the first time in that text and may
    /// read the issue. The notification fan-out listens to this (`notifications::fanout`).
    UserMentioned(UserMentioned),
    /// A user signed in from a device none of their current sessions has been used from (E04.10). A mail
    /// to the user follows with M26.
    NewDeviceSignIn(NewDeviceSignIn),
    /// A user asked to delete the account: it is disabled until the deletion is due (E04.11).
    AccountDeletionRequested(AccountChange),
    /// A pending account deletion was cancelled (the user signed in, or an administrator cancelled).
    AccountDeletionCancelled(AccountChange),
    /// An account was deleted for good; what it wrote stays with the ghost as author.
    AccountDeleted(AccountChange),
    /// A user turned two-factor authentication on: the first second factor (an authenticator app, a
    /// passkey or a security key) was confirmed (E04.8, E04.9).
    TwoFactorEnabled(TwoFactorChange),
    /// A user's last second factor was removed, by the user or by an administrator.
    TwoFactorDisabled(TwoFactorChange),
    /// A user's SSH key was added (E06.8).
    SshKeyAdded(SshKeyChange),
    /// A user's SSH key was deleted.
    SshKeyDeleted(SshKeyChange),
    /// A user registered a signing key (E20.4).
    SigningKeyAdded(SigningKeyChange),
    /// A user removed a signing key.
    SigningKeyDeleted(SigningKeyChange),
    /// A deploy key was added to a repository (E05.7).
    DeployKeyAdded(DeployKeyChange),
    /// A deploy key was deleted.
    DeployKeyDeleted(DeployKeyChange),
    /// A check reported a state for a commit (E12.3): a new context, or a new state of one.
    CommitStatusChanged(CommitStatusChange),
    /// A pull or push mirror started failing, or keeps failing (E18.2, E18.3).
    MirrorSyncFailed(MirrorSyncFailed),
    /// A version of a package was published (E23.1): the first file of a new version arrived.
    PackageCreated(PackageChange),
    /// A version of a package was deleted (by hand, with its package, or by a cleanup rule).
    PackageDeleted(PackageChange),
}

impl Event {
    /// A stable name of the kind, for logs and later for the event feed: `user.created`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::PackageCreated(_) => "package.created",
            Self::PackageDeleted(_) => "package.deleted",
            Self::UserCreated(_) => "user.created",
            Self::RepositoryCreated(_) => "repository.created",
            Self::RepositoryForked(_) => "repository.forked",
            Self::MirrorSyncFailed(_) => "repository.mirror_sync_failed",
            Self::RepositoryUpdated(_) => "repository.updated",
            Self::RepositoryVisibilityChanged(_) => "repository.visibility_changed",
            Self::RepositoryArchived(_) => "repository.archived",
            Self::RepositoryUnarchived(_) => "repository.unarchived",
            Self::RepositoryDeleted(_) => "repository.deleted",
            Self::RepositoryPushed(_) => "repository.pushed",
            Self::CollaboratorAdded(_) => "repository.collaborator_added",
            Self::CollaboratorChanged(_) => "repository.collaborator_changed",
            Self::CollaboratorRemoved(_) => "repository.collaborator_removed",
            Self::ReleasePublished(_) => "release.published",
            Self::ReleaseUpdated(_) => "release.updated",
            Self::ReleaseDeleted(_) => "release.deleted",
            Self::WikiChanged(_) => "wiki.changed",
            Self::RepositoryStarred(_) => "repository.starred",
            Self::RepositoryUnstarred(_) => "repository.unstarred",
            Self::OrganizationCreated(_) => "organization.created",
            Self::OrganizationUpdated(_) => "organization.updated",
            Self::OrganizationDeleted(_) => "organization.deleted",
            Self::RepositoryTransferStarted(_) => "repository.transfer_started",
            Self::RepositoryTransferDeclined(_) => "repository.transfer_declined",
            Self::RepositoryTransferCancelled(_) => "repository.transfer_cancelled",
            Self::RepositoryTransferred(_) => "repository.transferred",
            Self::TeamCreated(_) => "team.created",
            Self::TeamUpdated(_) => "team.updated",
            Self::TeamDeleted(_) => "team.deleted",
            Self::TeamMemberAdded(_) => "team.member_added",
            Self::TeamMemberRemoved(_) => "team.member_removed",
            Self::TeamRepositoryAdded(_) => "team.repository_added",
            Self::TeamRepositoryRemoved(_) => "team.repository_removed",
            Self::OrganizationMemberRemoved(_) => "organization.member_removed",
            Self::OrganizationMemberVisibilityChanged(_) => "organization.member_visibility_changed",
            Self::IssueOpened(_) => "issue.opened",
            Self::IssueEdited(_) => "issue.edited",
            Self::PullRequestHeadMoved(_) => "pull_request.head_moved",
            Self::PullRequestMerged(_) => "pull_request.merged",
            Self::PullReviewSubmitted(_) => "pull_request.review_submitted",
            Self::PullReviewDismissed(_) => "pull_request.review_dismissed",
            Self::PullReviewRequested(_) => "pull_request.review_requested",
            Self::PullReviewRequestRemoved(_) => "pull_request.review_request_removed",
            Self::PullThreadReplied(_) => "pull_request.thread_replied",
            Self::PullThreadResolved(_) => "pull_request.thread_resolved",
            Self::PullThreadReopened(_) => "pull_request.thread_reopened",
            Self::IssueClosed(_) => "issue.closed",
            Self::IssueReopened(_) => "issue.reopened",
            Self::IssueCommentCreated(_) => "issue.comment_created",
            Self::IssueCommentEdited(_) => "issue.comment_edited",
            Self::IssueCommentDeleted(_) => "issue.comment_deleted",
            Self::OrganizationLabelCreated(_) => "organization.label_created",
            Self::OrganizationLabelUpdated(_) => "organization.label_updated",
            Self::OrganizationLabelDeleted(_) => "organization.label_deleted",
            Self::IssueLabelAdded(_) => "issue.label_added",
            Self::IssueLabelRemoved(_) => "issue.label_removed",
            Self::IssueMilestoneChanged(_) => "issue.milestone_changed",
            Self::ProjectCreated(_) => "project.created",
            Self::ProjectUpdated(_) => "project.updated",
            Self::ProjectDeleted(_) => "project.deleted",
            Self::ProjectColumnCreated(_) => "project.column_created",
            Self::ProjectColumnUpdated(_) => "project.column_updated",
            Self::ProjectColumnDeleted(_) => "project.column_deleted",
            Self::ProjectCardAdded(_) => "project.card_added",
            Self::ProjectCardMoved(_) => "project.card_moved",
            Self::ProjectCardRemoved(_) => "project.card_removed",
            Self::IssueAssigned(_) => "issue.assigned",
            Self::IssueUnassigned(_) => "issue.unassigned",
            Self::IssueDependencyAdded(_) => "issue.dependency_added",
            Self::IssueDependencyRemoved(_) => "issue.dependency_removed",
            Self::IssueTimeLogged(_) => "issue.time_logged",
            Self::IssueTimeDeleted(_) => "issue.time_deleted",
            Self::IssueEstimateChanged(_) => "issue.estimate_changed",
            Self::IssuePinned(_) => "issue.pinned",
            Self::IssueUnpinned(_) => "issue.unpinned",
            Self::IssueLocked(_) => "issue.locked",
            Self::IssueUnlocked(_) => "issue.unlocked",
            Self::IssueDueDateChanged(_) => "issue.due_date_changed",
            Self::IssueReactionAdded(_) => "issue.reaction_added",
            Self::IssueReactionRemoved(_) => "issue.reaction_removed",
            Self::UserMentioned(_) => "user.mentioned",
            Self::NewDeviceSignIn(_) => "user.new_device_sign_in",
            Self::AccountDeletionRequested(_) => "user.deletion_requested",
            Self::AccountDeletionCancelled(_) => "user.deletion_cancelled",
            Self::AccountDeleted(_) => "user.deleted",
            Self::TwoFactorEnabled(_) => "user.two_factor_enabled",
            Self::TwoFactorDisabled(_) => "user.two_factor_disabled",
            Self::SshKeyAdded(_) => "ssh_key.added",
            Self::SshKeyDeleted(_) => "ssh_key.deleted",
            Self::SigningKeyAdded(_) => "gpg_key.added",
            Self::SigningKeyDeleted(_) => "gpg_key.deleted",
            Self::DeployKeyAdded(_) => "deploy_key.added",
            Self::DeployKeyDeleted(_) => "deploy_key.deleted",
            Self::CommitStatusChanged(_) => "commit_status.changed",
        }
    }
}

/// A user account was created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct UserCreated {
    /// The new user.
    pub user: UserId,
    /// The user's name at creation.
    pub name: String,
}

impl UserCreated {
    pub(crate) fn new(user: UserId, name: impl Into<String>) -> Self {
        Self {
            user,
            name: name.into(),
        }
    }
}

/// A repository was created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryCreated {
    /// The new repository.
    pub repository: RepoId,
    /// Its owner.
    pub owner: UserId,
    /// Its name at creation.
    pub name: String,
    /// Public or private.
    pub visibility: Visibility,
}

impl RepositoryCreated {
    pub(crate) fn new(
        repository: RepoId,
        owner: UserId,
        name: impl Into<String>,
        visibility: Visibility,
    ) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
            visibility,
        }
    }
}

/// A repository was forked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryForked {
    /// The new fork.
    pub repository: RepoId,
    /// The repository it was forked from.
    pub parent: RepoId,
    /// The owner of the fork.
    pub owner: UserId,
}

impl RepositoryForked {
    pub(crate) fn new(repository: RepoId, parent: RepoId, owner: UserId) -> Self {
        Self {
            repository,
            parent,
            owner,
        }
    }
}

/// A mirror of a repository could not be synchronised. The text has no credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MirrorSyncFailed {
    /// The repository.
    pub repository: RepoId,
    /// Its owner, who is told.
    pub owner: UserId,
    /// Its name.
    pub name: String,
    /// `pull` or `push`.
    pub direction: &'static str,
    /// What went wrong, short; the remote's own words may be in it, so it is data.
    pub error: String,
    /// Failures in a row, this one included.
    pub failures: u64,
}

impl MirrorSyncFailed {
    pub(crate) fn new(
        repository: RepoId,
        owner: UserId,
        name: impl Into<String>,
        direction: &'static str,
        error: impl Into<String>,
        failures: u64,
    ) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
            direction,
            error: error.into(),
            failures,
        }
    }
}

/// A repository's settings changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryUpdated {
    /// The repository.
    pub repository: RepoId,
    /// Its owner.
    pub owner: UserId,
    /// Its name after the change.
    pub name: String,
    /// The name before a rename; `None` when it kept its name.
    pub previous_name: Option<String>,
    /// The fields that changed, by their input names (`name`, `description`, `website`,
    /// `default_branch`).
    pub changed: Vec<&'static str>,
}

impl RepositoryUpdated {
    pub(crate) fn new(
        repository: RepoId,
        owner: UserId,
        name: impl Into<String>,
        previous_name: Option<String>,
        changed: Vec<&'static str>,
    ) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
            previous_name,
            changed,
        }
    }
}

/// A repository's visibility changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryVisibilityChanged {
    /// The repository.
    pub repository: RepoId,
    /// Its owner.
    pub owner: UserId,
    /// Its name.
    pub name: String,
    /// The visibility before.
    pub from: Visibility,
    /// The visibility now.
    pub to: Visibility,
}

impl RepositoryVisibilityChanged {
    pub(crate) fn new(
        repository: RepoId,
        owner: UserId,
        name: impl Into<String>,
        from: Visibility,
        to: Visibility,
    ) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
            from,
            to,
        }
    }
}

/// A repository went into the archive or out of it ([`Event::RepositoryArchived`],
/// [`Event::RepositoryUnarchived`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryArchiveState {
    /// The repository.
    pub repository: RepoId,
    /// Its owner.
    pub owner: UserId,
    /// Its name.
    pub name: String,
}

impl RepositoryArchiveState {
    pub(crate) fn new(repository: RepoId, owner: UserId, name: impl Into<String>) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
        }
    }
}

/// A repository was deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryDeleted {
    /// The deleted repository.
    pub repository: RepoId,
    /// Its owner.
    pub owner: UserId,
    /// Its name.
    pub name: String,
}

impl RepositoryDeleted {
    pub(crate) fn new(repository: RepoId, owner: UserId, name: impl Into<String>) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
        }
    }
}

/// References of a repository were updated by a push (`git-receive-pack` over HTTP; SSH follows).
///
/// Published after the push was stored and the references changed, once per push (an atomic or a
/// partly refused push publishes the references that did change). The actor of the envelope is the pusher.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryPushed {
    /// The repository.
    pub repository: RepoId,
    /// Its owner.
    pub owner: UserId,
    /// Its name at the time of the push.
    pub name: String,
    /// The references that changed, in the order the client sent them.
    pub refs: Vec<PushedRef>,
    /// The default branch this push set (the first push to an empty repository whose default branch it
    /// did not contain); `None` when it stayed as it was.
    pub default_branch: Option<String>,
    /// The push options the client sent (`git push -o key=value`), in order.
    pub push_options: Vec<String>,
}

impl RepositoryPushed {
    pub(crate) fn new(
        repository: RepoId,
        owner: UserId,
        name: impl Into<String>,
        refs: Vec<PushedRef>,
        default_branch: Option<String>,
        push_options: Vec<String>,
    ) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
            refs,
            default_branch,
            push_options,
        }
    }
}

/// One reference changed by a push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PushedRef {
    /// The full name (`refs/heads/main`, `refs/tags/v1`).
    pub name: String,
    /// The object id before the push (hexadecimal); `None` when the reference was created.
    pub old: Option<String>,
    /// The object id after the push (hexadecimal); `None` when the reference was deleted.
    pub new: Option<String>,
}

impl PushedRef {
    pub(crate) fn new(name: impl Into<String>, old: Option<String>, new: Option<String>) -> Self {
        Self {
            name: name.into(),
            old,
            new,
        }
    }
}

/// A user became a collaborator of a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CollaboratorAdded {
    /// The repository.
    pub repository: RepoId,
    /// The new collaborator.
    pub user: UserId,
    /// Their role.
    pub role: Role,
}

impl CollaboratorAdded {
    pub(crate) fn new(repository: RepoId, user: UserId, role: Role) -> Self {
        Self {
            repository,
            user,
            role,
        }
    }
}

/// A collaborator's role changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CollaboratorChanged {
    /// The repository.
    pub repository: RepoId,
    /// The collaborator.
    pub user: UserId,
    /// The new role.
    pub role: Role,
    /// The role before.
    pub previous_role: Role,
}

impl CollaboratorChanged {
    pub(crate) fn new(repository: RepoId, user: UserId, role: Role, previous_role: Role) -> Self {
        Self {
            repository,
            user,
            role,
            previous_role,
        }
    }
}

/// A collaborator was removed by an admin of the repository, or left it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CollaboratorRemoved {
    /// The repository.
    pub repository: RepoId,
    /// The former collaborator.
    pub user: UserId,
    /// The role they had.
    pub role: Role,
    /// They left on their own.
    pub left: bool,
}

impl CollaboratorRemoved {
    pub(crate) fn new(repository: RepoId, user: UserId, role: Role, left: bool) -> Self {
        Self {
            repository,
            user,
            role,
            left,
        }
    }
}

/// What happened to a release (E12.7): ids and the tag, never the notes (the payload of a webhook reads
/// the current state when it is cut).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReleaseChange {
    /// The repository.
    pub repository: RepoId,
    /// The release.
    pub release: ReleaseId,
    /// The tag of the release.
    pub tag: String,
    /// Whether the release is a draft after the change.
    pub draft: bool,
    /// Whether it is a pre-release after the change.
    pub prerelease: bool,
}

impl ReleaseChange {
    pub(crate) fn new(
        repository: RepoId,
        release: ReleaseId,
        tag: &str,
        draft: bool,
        prerelease: bool,
    ) -> Self {
        Self {
            repository,
            release,
            tag: tag.to_owned(),
            draft,
            prerelease,
        }
    }
}

/// What happened to a wiki (E17.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WikiChangeKind {
    /// A page was created.
    PageCreated,
    /// A page was changed.
    PageUpdated,
    /// A page was renamed.
    PageRenamed,
    /// A page was deleted.
    PageDeleted,
    /// A page was put back to an older text.
    PageReverted,
    /// A file (an image) was added.
    FileAdded,
    /// The wiki was pushed to with git.
    Pushed,
}

/// What happened to a wiki (E17.1): the page and the commit, never the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct WikiChange {
    /// The repository the wiki belongs to.
    pub repository: RepoId,
    /// What happened.
    pub kind: WikiChangeKind,
    /// The page (the new name of a rename); `None` for a push.
    pub page: Option<String>,
    /// The old name of a renamed page.
    pub from: Option<String>,
    /// The commit the wiki is at now (hexadecimal).
    pub commit: Option<String>,
}

impl WikiChange {
    pub(crate) fn new(
        repository: RepoId,
        kind: WikiChangeKind,
        page: Option<&str>,
        from: Option<&str>,
        commit: Option<&str>,
    ) -> Self {
        Self {
            repository,
            kind,
            page: page.map(str::to_owned),
            from: from.map(str::to_owned),
            commit: commit.map(str::to_owned),
        }
    }
}

/// A user starred a repository (published when the star is new).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryStarred {
    /// The repository.
    pub repository: RepoId,
    /// Who starred it.
    pub user: UserId,
}

impl RepositoryStarred {
    pub(crate) fn new(repository: RepoId, user: UserId) -> Self {
        Self { repository, user }
    }
}

/// A user took their star back (published when there was one).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryUnstarred {
    /// The repository.
    pub repository: RepoId,
    /// Who took the star back.
    pub user: UserId,
}

impl RepositoryUnstarred {
    pub(crate) fn new(repository: RepoId, user: UserId) -> Self {
        Self { repository, user }
    }
}

/// An organization was created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OrganizationCreated {
    /// The new organization.
    pub organization: UserId,
    /// Its name at creation.
    pub name: String,
    /// Its first owner.
    pub owner: UserId,
    /// Who may see it.
    pub visibility: OrgVisibility,
}

impl OrganizationCreated {
    pub(crate) fn new(
        organization: UserId,
        name: impl Into<String>,
        owner: UserId,
        visibility: OrgVisibility,
    ) -> Self {
        Self {
            organization,
            name: name.into(),
            owner,
            visibility,
        }
    }
}

/// An organization's settings changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OrganizationUpdated {
    /// The organization.
    pub organization: UserId,
    /// Its name after the change.
    pub name: String,
    /// The name before a rename; `None` when it kept its name.
    pub previous_name: Option<String>,
    /// The fields that changed, by their input names (`name`, `display_name`, `description`, `website`,
    /// `visibility`).
    pub changed: Vec<&'static str>,
}

impl OrganizationUpdated {
    pub(crate) fn new(
        organization: UserId,
        name: impl Into<String>,
        previous_name: Option<String>,
        changed: Vec<&'static str>,
    ) -> Self {
        Self {
            organization,
            name: name.into(),
            previous_name,
            changed,
        }
    }
}

/// An organization was deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OrganizationDeleted {
    /// The deleted organization.
    pub organization: UserId,
    /// Its name.
    pub name: String,
}

impl OrganizationDeleted {
    pub(crate) fn new(organization: UserId, name: impl Into<String>) -> Self {
        Self {
            organization,
            name: name.into(),
        }
    }
}

/// A team was created or deleted ([`Event::TeamCreated`], [`Event::TeamDeleted`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TeamChange {
    /// The organization.
    pub organization: UserId,
    /// The team.
    pub team: TeamId,
    /// Its name.
    pub name: String,
}

impl TeamChange {
    pub(crate) fn new(organization: UserId, team: TeamId, name: impl Into<String>) -> Self {
        Self {
            organization,
            team,
            name: name.into(),
        }
    }
}

/// A team's settings changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TeamUpdated {
    /// The organization.
    pub organization: UserId,
    /// The team.
    pub team: TeamId,
    /// Its name after the change.
    pub name: String,
    /// The fields that changed, by their input names (`name`, `description`, `role`, `units`,
    /// `includes_all_repositories`, `can_create_repositories`).
    pub changed: Vec<&'static str>,
}

impl TeamUpdated {
    pub(crate) fn new(
        organization: UserId,
        team: TeamId,
        name: impl Into<String>,
        changed: Vec<&'static str>,
    ) -> Self {
        Self {
            organization,
            team,
            name: name.into(),
            changed,
        }
    }
}

/// A user was put into or taken out of a team ([`Event::TeamMemberAdded`], [`Event::TeamMemberRemoved`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TeamMemberChange {
    /// The organization.
    pub organization: UserId,
    /// The team.
    pub team: TeamId,
    /// The user.
    pub user: UserId,
    /// They left on their own (removals only).
    pub left: bool,
}

impl TeamMemberChange {
    pub(crate) fn new(organization: UserId, team: TeamId, user: UserId, left: bool) -> Self {
        Self {
            organization,
            team,
            user,
            left,
        }
    }
}

/// A repository was added to or removed from a team's list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TeamRepositoryChange {
    /// The organization.
    pub organization: UserId,
    /// The team.
    pub team: TeamId,
    /// The repository.
    pub repository: RepoId,
}

impl TeamRepositoryChange {
    pub(crate) fn new(organization: UserId, team: TeamId, repository: RepoId) -> Self {
        Self {
            organization,
            team,
            repository,
        }
    }
}

/// A user is no member of an organization any more.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OrganizationMemberRemoved {
    /// The organization.
    pub organization: UserId,
    /// The former member.
    pub user: UserId,
    /// They left on their own (the organization, or their last team).
    pub left: bool,
}

impl OrganizationMemberRemoved {
    pub(crate) fn new(organization: UserId, user: UserId, left: bool) -> Self {
        Self {
            organization,
            user,
            left,
        }
    }
}

/// A membership of an organization was made public or concealed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OrganizationMemberVisibility {
    /// The organization.
    pub organization: UserId,
    /// The member.
    pub user: UserId,
    /// Public now (else concealed).
    pub public: bool,
}

impl OrganizationMemberVisibility {
    pub(crate) fn new(organization: UserId, user: UserId, public: bool) -> Self {
        Self {
            organization,
            user,
            public,
        }
    }
}

/// A pending transfer of a repository: started, declined or cancelled
/// ([`Event::RepositoryTransferStarted`], [`Event::RepositoryTransferDeclined`],
/// [`Event::RepositoryTransferCancelled`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryTransferRequest {
    /// The repository.
    pub repository: RepoId,
    /// Its owner (unchanged).
    pub owner: UserId,
    /// Its name.
    pub name: String,
    /// The new owner it was offered to.
    pub recipient: UserId,
}

impl RepositoryTransferRequest {
    pub(crate) fn new(repository: RepoId, owner: UserId, name: impl Into<String>, recipient: UserId) -> Self {
        Self {
            repository,
            owner,
            name: name.into(),
            recipient,
        }
    }
}

/// A repository has a new owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct RepositoryTransferred {
    /// The repository.
    pub repository: RepoId,
    /// Its name (unchanged).
    pub name: String,
    /// The owner before; `<previous owner>/<name>` leads to the repository from now on.
    pub previous_owner: UserId,
    /// The owner now.
    pub owner: UserId,
}

impl RepositoryTransferred {
    pub(crate) fn new(
        repository: RepoId,
        name: impl Into<String>,
        previous_owner: UserId,
        owner: UserId,
    ) -> Self {
        Self {
            repository,
            name: name.into(),
            previous_owner,
            owner,
        }
    }
}

/// A version of a package was published or deleted (E23.1): ids and names, never files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PackageChange {
    /// The owner (a user or an organization).
    pub owner: UserId,
    /// The package.
    pub package: PackageId,
    /// The version.
    pub version_id: PackageVersionId,
    /// The package type (`generic`, `container`).
    pub package_type: String,
    /// The package name.
    pub name: String,
    /// The version.
    pub version: String,
    /// The repository the package is linked to.
    pub repository: Option<RepoId>,
}

impl PackageChange {
    pub(crate) fn new(
        owner: UserId,
        package: PackageId,
        version_id: PackageVersionId,
        package_type: &str,
        name: &str,
        version: &str,
        repository: Option<RepoId>,
    ) -> Self {
        Self {
            owner,
            package,
            version_id,
            package_type: package_type.to_owned(),
            name: name.to_owned(),
            version: version.to_owned(),
            repository,
        }
    }
}

/// Something happened to an issue (opened, reopened).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueChange {
    /// The repository.
    pub repository: RepoId,
    /// The issue.
    pub issue: IssueId,
    /// Its number in the repository.
    pub number: i64,
}

impl IssueChange {
    pub(crate) fn new(repository: RepoId, issue: IssueId, number: i64) -> Self {
        Self {
            repository,
            issue,
            number,
        }
    }
}

/// An issue's title or body was edited.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueEdited {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The fields that changed: `title`, `body`.
    pub changed: Vec<&'static str>,
}

impl IssueEdited {
    pub(crate) fn new(issue: IssueChange, changed: Vec<&'static str>) -> Self {
        Self { issue, changed }
    }
}

/// The head branch of an open pull request moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullRequestHeadMoved {
    /// The pull request (an issue of kind pull request).
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The head commit before (hexadecimal).
    pub old_head: String,
    /// The head commit after.
    pub new_head: String,
    /// The old head is not an ancestor of the new one.
    pub force_pushed: bool,
    /// How many commits the move added.
    pub new_commits: u64,
}

impl PullRequestHeadMoved {
    pub(crate) fn new(
        issue: IssueChange,
        old_head: String,
        new_head: String,
        force_pushed: bool,
        new_commits: u64,
    ) -> Self {
        Self {
            issue,
            old_head,
            new_head,
            force_pushed,
            new_commits,
        }
    }
}

/// A pull request was merged (E11.4, E11.5).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullRequestMerged {
    /// The pull request (an issue of kind pull request).
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The commit that holds the work on the base branch (hexadecimal).
    pub merge_commit: String,
    /// The style (`merge`, `squash`, `rebase`, `fast_forward_only`), or `manual` for a merge found after a
    /// push to the base branch.
    pub style: String,
}

impl PullRequestMerged {
    pub(crate) fn new(issue: IssueChange, merge_commit: String, style: String) -> Self {
        Self {
            issue,
            merge_commit,
            style,
        }
    }
}

/// A review of a pull request was submitted (E11.9).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullReviewSubmitted {
    /// The pull request (an issue of kind pull request).
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The review.
    pub review: cove_store::ids::ReviewId,
    /// The verdict: `approved`, `changes_requested` or `commented`.
    pub state: String,
    /// The timeline entry of the submission.
    pub entry: cove_store::ids::TimelineId,
}

impl PullReviewSubmitted {
    pub(crate) fn new(
        issue: IssueChange,
        review: cove_store::ids::ReviewId,
        state: String,
        entry: cove_store::ids::TimelineId,
    ) -> Self {
        Self {
            issue,
            review,
            state,
            entry,
        }
    }
}

/// A review of a pull request changed (dismissed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullReviewChange {
    /// The pull request.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The review.
    pub review: cove_store::ids::ReviewId,
}

impl PullReviewChange {
    pub(crate) fn new(issue: IssueChange, review: cove_store::ids::ReviewId) -> Self {
        Self { issue, review }
    }
}

/// A review was requested from a user, or the request was taken back. For a team there is one event per
/// member.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullReviewRequest {
    /// The pull request.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The user asked (a member of the team for a team request).
    pub user: UserId,
    /// The team the request went to, if it did.
    pub team: Option<cove_store::ids::TeamId>,
}

impl PullReviewRequest {
    pub(crate) fn new(issue: IssueChange, user: UserId, team: Option<cove_store::ids::TeamId>) -> Self {
        Self { issue, user, team }
    }
}

/// Something happened to a thread of inline comments of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PullThreadChange {
    /// The pull request.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The thread.
    pub thread: cove_store::ids::ReviewThreadId,
    /// The timeline entry of a reply published at once; `None` otherwise.
    pub entry: Option<cove_store::ids::TimelineId>,
}

impl PullThreadChange {
    pub(crate) fn new(
        issue: IssueChange,
        thread: cove_store::ids::ReviewThreadId,
        entry: Option<cove_store::ids::TimelineId>,
    ) -> Self {
        Self { issue, thread, entry }
    }
}

/// An issue was closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueClosed {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// Why.
    pub reason: StateReason,
}

impl IssueClosed {
    pub(crate) fn new(issue: IssueChange, reason: StateReason) -> Self {
        Self { issue, reason }
    }
}

/// A comment of an issue was created, edited or deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueCommentChange {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The comment.
    pub comment: CommentId,
}

impl IssueCommentChange {
    pub(crate) fn new(issue: IssueChange, comment: CommentId) -> Self {
        Self { issue, comment }
    }
}

/// An organization label was created, changed or deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct OrganizationLabelChange {
    /// The organization.
    pub organization: UserId,
    /// The label (in the table of organization labels).
    pub label: LabelId,
}

impl OrganizationLabelChange {
    pub(crate) fn new(organization: UserId, label: LabelId) -> Self {
        Self { organization, label }
    }
}

/// A label was put on or taken off an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueLabelChange {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The label: its id in the table of repository labels, or (`organization` set) of organization labels.
    pub label: LabelId,
    /// An organization label (E10.21).
    pub organization: bool,
}

impl IssueLabelChange {
    pub(crate) fn new(issue: IssueChange, label: LabelId) -> Self {
        Self {
            issue,
            label,
            organization: false,
        }
    }

    pub(crate) fn organization(issue: IssueChange, label: LabelId) -> Self {
        Self {
            issue,
            label,
            organization: true,
        }
    }
}

/// The milestone of an issue changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueMilestoneChanged {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The milestone before; `None`: none.
    pub from: Option<MilestoneId>,
    /// The milestone after; `None`: none.
    pub to: Option<MilestoneId>,
}

impl IssueMilestoneChanged {
    pub(crate) fn new(issue: IssueChange, from: Option<MilestoneId>, to: Option<MilestoneId>) -> Self {
        Self { issue, from, to }
    }
}

/// A project was created, changed or deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProjectChange {
    /// The project.
    pub project: ProjectId,
    /// Its repository, for a repository project.
    pub repository: Option<RepoId>,
    /// The organization or user that owns it (for a repository project: the owner of the repository).
    pub owner: UserId,
}

impl ProjectChange {
    pub(crate) fn new(project: ProjectId, repository: Option<RepoId>, owner: UserId) -> Self {
        Self {
            project,
            repository,
            owner,
        }
    }
}

/// A column of a project was created, changed or deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProjectColumnChange {
    /// The project.
    #[serde(flatten)]
    pub project: ProjectChange,
    /// The column.
    pub column: ProjectColumnId,
}

impl ProjectColumnChange {
    pub(crate) fn new(project: ProjectChange, column: ProjectColumnId) -> Self {
        Self { project, column }
    }
}

/// A card of a project was added, moved or removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ProjectCardChange {
    /// The project.
    #[serde(flatten)]
    pub project: ProjectChange,
    /// The card.
    pub card: ProjectCardId,
    /// The issue (or pull request) on the card.
    pub issue: IssueId,
    /// The column the card is in now (removed: the column it was in).
    pub column: ProjectColumnId,
    /// Moved: the column before.
    pub from_column: Option<ProjectColumnId>,
}

impl ProjectCardChange {
    pub(crate) fn new(
        project: ProjectChange,
        card: ProjectCardId,
        issue: IssueId,
        column: ProjectColumnId,
        from_column: Option<ProjectColumnId>,
    ) -> Self {
        Self {
            project,
            card,
            issue,
            column,
            from_column,
        }
    }
}

/// A user was assigned to or taken off an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueAssigneeChange {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The user.
    pub user: UserId,
}

impl IssueAssigneeChange {
    pub(crate) fn new(issue: IssueChange, user: UserId) -> Self {
        Self { issue, user }
    }
}

/// A dependency between two issues was added or removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueDependencyChange {
    /// The blocked issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The issue that blocks it.
    pub blocker: IssueId,
}

impl IssueDependencyChange {
    pub(crate) fn new(issue: IssueChange, blocker: IssueId) -> Self {
        Self { issue, blocker }
    }
}

/// Tracked time or the estimate of an issue changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueTimeChange {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The seconds logged or deleted, or the new estimate.
    pub seconds: i64,
}

impl IssueTimeChange {
    pub(crate) fn new(issue: IssueChange, seconds: i64) -> Self {
        Self { issue, seconds }
    }
}
/// The conversation of an issue was locked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueLockChange {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// Why; `None`: no reason given.
    pub reason: Option<LockReason>,
}

impl IssueLockChange {
    pub(crate) fn new(issue: IssueChange, reason: Option<LockReason>) -> Self {
        Self { issue, reason }
    }
}

/// The due date of an issue changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueDueChange {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The due date now; `None`: removed.
    pub due_at: Option<Timestamp>,
}

impl IssueDueChange {
    pub(crate) fn new(issue: IssueChange, due_at: Option<Timestamp>) -> Self {
        Self { issue, due_at }
    }
}

/// A user reacted to an issue or a comment, or took the reaction back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueReactionChange {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The comment; `None`: the issue itself.
    pub comment: Option<CommentId>,
    /// Who reacted.
    pub user: UserId,
    /// The reaction.
    pub reaction: Reaction,
}

impl IssueReactionChange {
    pub(crate) fn new(
        issue: IssueChange,
        comment: Option<CommentId>,
        user: UserId,
        reaction: Reaction,
    ) -> Self {
        Self {
            issue,
            comment,
            user,
            reaction,
        }
    }
}

/// A user was mentioned in the body of an issue (`comment` `None`) or in a comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct UserMentioned {
    /// The issue.
    #[serde(flatten)]
    pub issue: IssueChange,
    /// The comment; `None`: the body of the issue.
    pub comment: Option<CommentId>,
    /// The mentioned user.
    pub user: UserId,
}

impl UserMentioned {
    pub(crate) fn new(issue: IssueChange, comment: Option<CommentId>, user: UserId) -> Self {
        Self { issue, comment, user }
    }
}

/// A check reported a state for a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct CommitStatusChange {
    /// The repository.
    pub repository: RepoId,
    /// The status.
    pub status: cove_store::ids::CommitStatusId,
    /// The commit (hexadecimal).
    pub sha: String,
    /// The context.
    pub context: String,
    /// The state now.
    pub state: String,
    /// The link to the details; empty: none.
    pub target_url: String,
    /// The description; empty: none.
    pub description: String,
    /// The context was reported for the first time for this commit.
    pub created: bool,
}

impl CommitStatusChange {
    #[allow(clippy::too_many_arguments, reason = "the fields of one record")]
    pub(crate) fn new(
        repository: RepoId,
        status: cove_store::ids::CommitStatusId,
        sha: String,
        context: String,
        state: String,
        target_url: String,
        description: String,
        created: bool,
    ) -> Self {
        Self {
            repository,
            status,
            sha,
            context,
            state,
            target_url,
            description,
            created,
        }
    }
}

/// An event as subscribers receive it: what happened, who caused it and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Envelope {
    /// What happened.
    pub event: Event,
    /// Who caused it.
    pub actor: ActorRef,
    /// The time of the command that caused it (the time its rows carry).
    pub at: Timestamp,
}

impl Envelope {
    pub(crate) fn new(event: Event, actor: ActorRef, at: Timestamp) -> Self {
        Self { event, actor, at }
    }
}

/// What a subscriber returns: an error is logged, never passed to the publisher.
pub type SubscriberResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
type InlineHandler = Box<dyn Fn(&Envelope) -> SubscriberResult + Send + Sync>;
type TaskHandler = Arc<dyn Fn(Arc<Envelope>) -> BoxFuture<SubscriberResult> + Send + Sync>;

enum Handler {
    Inline(InlineHandler),
    Task(TaskHandler),
    Ordered(OrderedHandler),
}

/// The events of one commit, with the guard that keeps the bus busy until they are handled.
type Batch = (Running, Arc<[Arc<Envelope>]>);

/// A task subscriber that sees every event in delivery order: one worker task per bus, fed by a queue
/// (made on the first delivery, inside the runtime).
struct OrderedHandler {
    handler: TaskHandler,
    queue: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<Batch>>,
}

struct Subscriber {
    name: &'static str,
    handler: Handler,
}

/// Registers the subscribers; [`build`](Self::build) freezes them into an [`EventBus`].
#[derive(Default)]
pub struct EventBusBuilder {
    subscribers: Vec<Subscriber>,
}

impl EventBusBuilder {
    /// Registers a subscriber that runs inline: synchronously on the publisher's task, right after the
    /// commit and before the command returns. It delays the command, so keep it cheap; it must not block.
    pub fn inline<F>(mut self, name: &'static str, handler: F) -> Self
    where
        F: Fn(&Envelope) -> SubscriberResult + Send + Sync + 'static,
    {
        self.subscribers.push(Subscriber {
            name,
            handler: Handler::Inline(Box::new(handler)),
        });
        self
    }

    /// Registers a subscriber that runs on its own tokio task after the commit. The command does not wait
    /// for it; the events of one commit reach it in order. Work in flight is lost if the process dies:
    /// work that must not be lost waits for the job workers (M06).
    pub fn task<F, Fut>(mut self, name: &'static str, handler: F) -> Self
    where
        F: Fn(Arc<Envelope>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = SubscriberResult> + Send + 'static,
    {
        let handler: TaskHandler = Arc::new(move |envelope| Box::pin(handler(envelope)));
        self.subscribers.push(Subscriber {
            name,
            handler: Handler::Task(handler),
        });
        self
    }

    /// Like [`task`](Self::task), but the events of all commits reach the subscriber one after the other,
    /// in the order they were delivered: the handling of one event is finished before the next one starts.
    /// For subscribers whose work builds on that of earlier events (the notification fan-out: who follows
    /// an issue after it was opened decides who hears of the first comment).
    pub fn ordered_task<F, Fut>(mut self, name: &'static str, handler: F) -> Self
    where
        F: Fn(Arc<Envelope>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = SubscriberResult> + Send + 'static,
    {
        let handler: TaskHandler = Arc::new(move |envelope| Box::pin(handler(envelope)));
        self.subscribers.push(Subscriber {
            name,
            handler: Handler::Ordered(OrderedHandler {
                handler,
                queue: std::sync::OnceLock::new(),
            }),
        });
        self
    }

    /// The bus with the registered subscribers.
    pub fn build(self) -> EventBus {
        EventBus {
            inner: Arc::new(Inner {
                subscribers: self.subscribers,
                running: AtomicUsize::new(0),
                idle: Notify::new(),
                tap: tokio::sync::broadcast::channel(TAP_CAPACITY).0,
            }),
        }
    }
}

/// The in-process event bus: delivers committed events to the subscribers registered at start. Cheap to
/// clone. [`EventBus::default`] has no subscribers.
#[derive(Clone)]
pub struct EventBus {
    inner: Arc<Inner>,
}

struct Inner {
    subscribers: Vec<Subscriber>,
    /// Task subscribers still running.
    running: AtomicUsize,
    /// Notified when `running` drops to zero.
    idle: Notify,
    /// Every delivered event, for listeners that only watch (the MCP resource subscriptions).
    tap: tokio::sync::broadcast::Sender<Arc<Envelope>>,
}

/// How many events a watcher may fall behind before it loses the oldest ones.
const TAP_CAPACITY: usize = 1024;

impl Default for EventBus {
    fn default() -> Self {
        EventBusBuilder::default().build()
    }
}

impl fmt::Debug for EventBus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventBus")
            .field("subscribers", &self.subscriber_names().collect::<Vec<_>>())
            .field("running", &self.running_tasks())
            .finish()
    }
}

impl EventBus {
    /// A builder to register subscribers.
    pub fn builder() -> EventBusBuilder {
        EventBusBuilder::default()
    }

    /// The names of the registered subscribers, in registration order.
    pub fn subscriber_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.inner.subscribers.iter().map(|s| s.name)
    }

    /// A watcher of every event delivered from now on, in delivery order (the events of one commit
    /// together). A watcher that falls more than 1,024 events behind misses the oldest
    /// ([`tokio::sync::broadcast::error::RecvError::Lagged`]); the durable record is the event feed
    /// ([`crate::feed`]).
    pub fn watch(&self) -> tokio::sync::broadcast::Receiver<Arc<Envelope>> {
        self.inner.tap.subscribe()
    }

    /// The number of task subscribers still running.
    pub fn running_tasks(&self) -> usize {
        self.inner.running.load(Ordering::SeqCst)
    }

    /// Waits until no task subscriber is running (at shutdown, before the store closes, and in tests).
    pub async fn wait_idle(&self) {
        loop {
            // Created before the check: `notify_waiters` wakes every `Notified` that exists at that time.
            let idle = self.inner.idle.notified();
            if self.running_tasks() == 0 {
                return;
            }
            idle.await;
        }
    }

    /// Delivers the events of one committed unit of work. Called only after the commit.
    pub(crate) fn deliver(&self, envelopes: Vec<Envelope>) {
        if envelopes.is_empty() {
            return;
        }
        let envelopes: Arc<[Arc<Envelope>]> = envelopes.into_iter().map(Arc::new).collect();
        if self.inner.tap.receiver_count() > 0 {
            for envelope in envelopes.iter() {
                // A full channel drops the oldest event for a slow watcher; there is nobody to tell.
                let _ = self.inner.tap.send(Arc::clone(envelope));
            }
        }
        for subscriber in &self.inner.subscribers {
            match &subscriber.handler {
                Handler::Inline(handler) => {
                    for envelope in envelopes.iter() {
                        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| handler(envelope)));
                        report(subscriber.name, envelope, outcome);
                    }
                }
                Handler::Task(handler) => {
                    let handler = Arc::clone(handler);
                    let envelopes = Arc::clone(&envelopes);
                    let name = subscriber.name;
                    let guard = Running::start(&self.inner);
                    // Background work: its queries stay out of the store-wide total that tests count
                    // around a request (cove_store::background).
                    tokio::spawn(cove_store::background(async move {
                        let _guard = guard;
                        for envelope in envelopes.iter() {
                            let outcome = CatchUnwind(handler(Arc::clone(envelope))).await;
                            report(name, envelope, outcome);
                        }
                    }));
                }
                Handler::Ordered(ordered) => {
                    let name = subscriber.name;
                    let queue = ordered.queue.get_or_init(|| {
                        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<Batch>();
                        let handler = Arc::clone(&ordered.handler);
                        // The worker ends when the bus (and with it the sender) is dropped.
                        tokio::spawn(cove_store::background(async move {
                            while let Some((guard, envelopes)) = receiver.recv().await {
                                for envelope in envelopes.iter() {
                                    let outcome = CatchUnwind(handler(Arc::clone(envelope))).await;
                                    report(name, envelope, outcome);
                                }
                                drop(guard);
                            }
                        }));
                        sender
                    });
                    let batch = (Running::start(&self.inner), Arc::clone(&envelopes));
                    if queue.send(batch).is_err() {
                        tracing::error!(subscriber = name, "the ordered subscriber's worker has stopped");
                    }
                }
            }
        }
    }
}

/// Logs the failure of a subscriber; success is silent.
fn report(subscriber: &'static str, envelope: &Envelope, outcome: std::thread::Result<SubscriberResult>) {
    match outcome {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(
            subscriber,
            event = envelope.event.kind(),
            error = %error,
            "event subscriber failed"
        ),
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("(no message)");
            tracing::error!(
                subscriber,
                event = envelope.event.kind(),
                panic = message,
                "event subscriber panicked"
            );
        }
    }
}

/// Counts a running task subscriber; dropping it (also while unwinding) counts it down.
struct Running(Arc<Inner>);

impl Running {
    fn start(inner: &Arc<Inner>) -> Self {
        inner.running.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(inner))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.0.running.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// Polls a future and turns a panic into an `Err`, so one failing event does not stop the delivery of the
/// next ones.
struct CatchUnwind<T>(BoxFuture<T>);

impl<T> Future for CatchUnwind<T> {
    type Output = std::thread::Result<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let future = self.get_mut().0.as_mut();
        match std::panic::catch_unwind(AssertUnwindSafe(|| future.poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    }
}

/// A user signed in from a device that is new to them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct NewDeviceSignIn {
    /// The user.
    pub user: UserId,
    /// The new session.
    pub session: SessionId,
    /// The device summary (browser and system); empty when unknown.
    pub device: String,
    /// The client address, if known.
    pub address: Option<String>,
}

impl NewDeviceSignIn {
    pub(crate) fn new(user: UserId, session: SessionId, device: String, address: Option<String>) -> Self {
        Self {
            user,
            session,
            device,
            address,
        }
    }
}

/// Two-factor authentication of a user was turned on or off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TwoFactorChange {
    /// The user.
    pub user: UserId,
}

impl TwoFactorChange {
    pub(crate) fn new(user: UserId) -> Self {
        Self { user }
    }
}

/// A step of an account deletion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct AccountChange {
    /// The account.
    pub user: UserId,
    /// Its name.
    pub name: String,
    /// When the deletion is due (only for a request).
    pub due_at: Option<Timestamp>,
}

impl AccountChange {
    pub(crate) fn new(user: UserId, name: String, due_at: Option<Timestamp>) -> Self {
        Self { user, name, due_at }
    }
}

/// An SSH key was added or deleted ([`Event::SshKeyAdded`], [`Event::SshKeyDeleted`]). The key itself is
/// public; its fingerprint identifies it in the security log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SshKeyChange {
    /// The key (named `key_id`: a field called `key` would be redacted from the log as a secret).
    pub key_id: SshKeyId,
    /// The owner.
    pub user: UserId,
    /// The key type, for example `ssh-ed25519`.
    pub key_type: String,
    /// The SHA-256 fingerprint.
    pub fingerprint: String,
}

impl SshKeyChange {
    pub(crate) fn new(
        key: SshKeyId,
        user: UserId,
        key_type: impl Into<String>,
        fingerprint: impl Into<String>,
    ) -> Self {
        Self {
            key_id: key,
            user,
            key_type: key_type.into(),
            fingerprint: fingerprint.into(),
        }
    }
}

/// A signing key was added or deleted ([`Event::SigningKeyAdded`], [`Event::SigningKeyDeleted`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct SigningKeyChange {
    /// The key (named `key_id`: a field called `key` would be redacted from the log as a secret).
    pub key_id: i64,
    /// The owner.
    pub user: UserId,
    /// `openpgp` or `ssh`.
    pub kind: String,
    /// The fingerprint.
    pub fingerprint: String,
}

impl SigningKeyChange {
    pub(crate) fn new(
        key: i64,
        user: UserId,
        kind: impl Into<String>,
        fingerprint: impl Into<String>,
    ) -> Self {
        Self {
            key_id: key,
            user,
            kind: kind.into(),
            fingerprint: fingerprint.into(),
        }
    }
}

/// A deploy key was added or deleted ([`Event::DeployKeyAdded`], [`Event::DeployKeyDeleted`]). The key
/// itself is public; its fingerprint identifies it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct DeployKeyChange {
    /// The key (named `key_id`: a field called `key` would be redacted from the log as a secret).
    pub key_id: SshKeyId,
    /// The repository it is bound to.
    pub repository: RepoId,
    /// The key type, for example `ssh-ed25519`.
    pub key_type: String,
    /// The SHA-256 fingerprint.
    pub fingerprint: String,
    /// Whether the key only reads.
    pub read_only: bool,
}

impl DeployKeyChange {
    pub(crate) fn new(
        key: SshKeyId,
        repository: RepoId,
        key_type: impl Into<String>,
        fingerprint: impl Into<String>,
        read_only: bool,
    ) -> Self {
        Self {
            key_id: key,
            repository,
            key_type: key_type.into(),
            fingerprint: fingerprint.into(),
            read_only,
        }
    }
}
