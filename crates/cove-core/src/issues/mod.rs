//! Issues (E10.1): the per-repository numbering shared with pull requests, issues with a title, a body,
//! an author and an open or closed state, their comments, a typed timeline of what happened, the history
//! of edited content, and the per-repository switch of the issues unit.
//!
//! | Function | What |
//! |---|---|
//! | [`create_issue`], [`get_issue`], [`update_issue`] | open, read, edit the title and body |
//! | [`close_issue`], [`reopen_issue`] | the state, with a [`StateReason`] when closing |
//! | [`create_comment`], [`edit_comment`], [`delete_comment`] | comments (entries of the timeline) |
//! | [`list_timeline`] | the timeline, oldest first, cursor-paginated |
//! | [`list_content_versions`] | the stored versions of an edited body or comment, newest first (deleting one: `history.rs`, E10.20) |
//! | [`list_participants`] | the author and everyone who commented |
//! | [`issues_enabled`], [`set_issues_enabled`] | the switch of the unit |
//!
//! Who may do what is decided in `policy.rs` (its module documentation has the table) on top of the access
//! check of `repos/access.rs`; a scan in `tests/issues.rs` proves that every public function here calls
//! into both.
//!
//! # Numbers
//!
//! Every repository has one sequence of numbers for issues and pull requests (`IssueKind`), given out in
//! the creating transaction by one upsert of `issue_indexes` (ported from Gitea's resource index). Numbers
//! start at 1, are never given out twice and are not reused when an issue is deleted (M33). Issues are
//! addressed by [`IssueRef`]: the repository and the number.
//!
//! # Content
//!
//! Titles, bodies and comments are user content: stored as given (a title is trimmed), never interpreted
//! here (Markdown is rendered by the interfaces). The first edit of a body or comment stores its original
//! as a version too, so [`list_content_versions`] shows the complete history; content never edited has
//! none. A body may be empty, a comment may not.
//!
//! # Timeline
//!
//! What happened after an issue was opened is its timeline: [`TimelineEntry`] with a [`TimelineEvent`]
//! (a comment, closed, reopened, title changed; later work adds labels, milestones, assignees, references
//! as new variants). The order is by time, then by id. Deleting a comment removes its entry and its
//! versions and lowers the comment count; the other entries and the cursors of the list stay valid.
//!
//! # Events
//!
//! [`Event::IssueOpened`], [`Event::IssueEdited`], [`Event::IssueClosed`], [`Event::IssueReopened`],
//! [`Event::IssueCommentCreated`], [`Event::IssueCommentEdited`], [`Event::IssueCommentDeleted`]; the
//! switch publishes [`Event::RepositoryUpdated`] with `issues_enabled`. A call that changes nothing
//! (closing a closed issue, an edit to the same text) publishes nothing.

pub(crate) mod assignees;
mod attach;
mod bulk;
mod closing;
mod commit_refs;
mod dependencies;
mod flags;
mod history;
pub(crate) mod labels;
pub(crate) mod mentions;
pub(crate) mod milestones;
mod org_labels;
pub(crate) mod policy;
mod query;
mod reactions;
mod references;
pub(crate) mod refs;
mod settings;
mod surface;
mod template_form;
mod template_parse;
mod templates;
mod time_tracking;

pub(crate) use query::PullConditions;
pub use query::{
    DetailedIssue, IssueCounts, IssueQuery, IssueRepository, IssueSort, ListedIssue, ListedLabel,
    StateFilter, TEXT_MAX_LEN, count_issues, list_issues, list_issues_detailed,
};
pub use surface::{
    ListRepositoryTime, RepositoryComment, RepositoryTime, delete_issue, get_repository_comment,
    list_issue_subscribers, list_repository_comments, list_repository_time,
};

pub use assignees::{AssigneeChange, add_assignee, list_assignees, remove_assignee};
pub use attach::{
    AttachmentTarget, IssueAttachmentUpload, add_issue_attachment, attach_files, begin_issue_attachment,
    comment_target, get_issue_attachment, list_issue_attachments, list_thread_attachments,
};
pub use bulk::{BulkChange, BulkFailure, BulkOutcome, BulkResult, MAX_BULK_ISSUES, bulk_update_issues};
pub use closing::{CommitMention, KeywordAction, parse_commit_message};
pub(crate) use commit_refs::on_push as on_commit_push;
pub use commit_refs::{JOB as COMMIT_REFS_JOB, MAX_COMMITS_PER_PUSH, run_job as run_commit_refs_job};
pub use dependencies::{
    Dependencies, DependencyChange, DependencyIssue, MAX_DEPENDENCIES, Relation, add_dependency,
    list_dependencies, remove_dependency,
};
pub use flags::{
    LockReason, PINS_MAX, list_pinned_issues, lock_issue, pin_issue, set_due_date, unlock_issue, unpin_issue,
};
pub use history::delete_content_version;
pub use labels::{
    CreateLabel, DefaultLabel, Label, LabelOrigin, LabelRef, UpdateLabel, add_issue_label,
    create_default_labels, create_label, default_labels, delete_label, get_label, list_issue_labels,
    list_labels, remove_issue_label, update_label,
};
pub use mentions::{MENTIONS_MAX, extract_mentions, resolve_mentions};
pub use milestones::{
    CreateMilestone, Milestone, MilestoneRef, UpdateMilestone, close_milestone, create_milestone,
    delete_milestone, get_milestone, issue_milestone, list_milestones, reopen_milestone, set_issue_milestone,
    update_milestone,
};
pub use org_labels::{
    CreateOrgLabel, UpdateOrgLabel, create_org_label, delete_org_label, get_org_label, list_org_labels,
    update_org_label,
};
pub use reactions::{
    REACTION_COMMENTS_MAX, REACTION_USERS_MAX, REACTIONS, Reaction, ReactionGroup, ReactionTarget,
    TargetReactions, add_reaction, list_conversation_reactions, list_reactions, remove_reaction,
};
pub use settings::{
    IssueSettings, TimeTrackers, UpdateIssueSettings, get_issue_settings, update_issue_settings,
};
pub use template_form::{Answer, FormAnswers};
pub use templates::{
    ContactLink, DIR_ENTRIES, FILE_BYTES, FieldKind, FormField, FormOption, IssueTemplate, IssueTemplates,
    TemplateConfig, TemplateIssue, TemplateKind, TemplateProblem, get_issue_template, list_issue_templates,
    list_pull_request_templates, prepare_template_issue, render_template_issue,
};
pub use time_tracking::{
    AddTime, MAX_ENTRY_SECONDS, MAX_ESTIMATE_SECONDS, MyTimeEntry, Stopwatch, TimeEntry, TimeSummary,
    TimeTotals, UserTime, add_time, cancel_stopwatch, delete_time, get_time_summary, list_my_time, list_time,
    milestone_time, my_stopwatch, set_estimate, start_stopwatch, stop_stopwatch,
};

use cove_store::Timestamp;
use cove_store::ids::{CommentId, IssueId, LabelId, MilestoneId, ProjectId, RepoId, TimelineId, UserId};
use cove_store::issues::{
    self as store, IssueRow, ListTimeline, ListVersions, NewEntry, NewIssue, NewVersion, TimelineRow,
    VersionRow,
};
use cove_store::repos as repo_store;
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, Validation, codes};
use crate::events::{Event, IssueChange, IssueClosed, IssueCommentChange, IssueEdited, RepositoryUpdated};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Authorized, Db, Resolver, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::uow::UnitOfWork;

/// The longest title, in characters (Gitea's limit).
pub const TITLE_MAX_LEN: usize = 255;
/// The longest body of an issue or comment, in characters.
pub const BODY_MAX_LEN: usize = 65_536;

/// The list name inside the cursors of [`list_timeline`].
const TIMELINE_LIST: &str = "issue_timeline";
/// The list name inside the cursors of [`list_content_versions`].
const VERSIONS_LIST: &str = "issue_content_versions";

/// An issue of a repository: the repository and the number. In JSON `{"repo": ..., "number": 7}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct IssueRef {
    /// The repository.
    pub repo: RepoRef,
    /// The number in the repository.
    pub number: i64,
}

impl IssueRef {
    /// The issue `number` of `repo`.
    pub fn new(repo: impl Into<RepoRef>, number: i64) -> Self {
        Self {
            repo: repo.into(),
            number,
        }
    }
}

/// What a numbered item of a repository is. Both share the numbers of the repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IssueKind {
    /// An issue.
    Issue,
    /// A pull request (M13).
    PullRequest,
}

impl IssueKind {
    pub(crate) fn as_db(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::PullRequest => "pull_request",
        }
    }

    pub(crate) fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "issue" => Ok(Self::Issue),
            "pull_request" => Ok(Self::PullRequest),
            other => {
                tracing::error!(kind = other, "unknown issue kind in the database");
                Err(Error::Internal)
            }
        }
    }

    /// The unit whose permission and switch apply.
    pub fn unit(self) -> Unit {
        match self {
            Self::Issue => Unit::Issues,
            Self::PullRequest => Unit::PullRequests,
        }
    }
}

/// Open or closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueState {
    /// Open.
    Open,
    /// Closed.
    Closed,
}

/// Why an issue was closed (GitHub's state reasons; Gitea has none).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateReason {
    /// Done. The default.
    #[default]
    Completed,
    /// Will not be done.
    NotPlanned,
    /// Another issue covers it.
    Duplicate,
}

impl StateReason {
    fn as_db(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::NotPlanned => "not_planned",
            Self::Duplicate => "duplicate",
        }
    }

    fn from_db(text: &str) -> Result<Self, Error> {
        match text {
            "completed" => Ok(Self::Completed),
            "not_planned" => Ok(Self::NotPlanned),
            "duplicate" => Ok(Self::Duplicate),
            other => {
                tracing::error!(reason = other, "unknown state reason in the database");
                Err(Error::Internal)
            }
        }
    }
}

/// A user as shown with issues, comments and timeline entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct IssueUser {
    /// The id.
    pub id: UserId,
    /// The name.
    pub name: String,
    /// The display name; empty when not given.
    pub display_name: String,
}

impl IssueUser {
    /// The user of stored columns; `None` when the account is gone (or for the server).
    pub(crate) fn of(id: Option<UserId>, name: Option<String>, display_name: Option<String>) -> Option<Self> {
        id.map(|id| Self {
            id,
            name: name.unwrap_or_default(),
            display_name: display_name.unwrap_or_default(),
        })
    }
}

/// An issue (or, from M13, a pull request as an issue).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Issue {
    /// The id.
    pub id: IssueId,
    /// The repository.
    pub repository: RepoId,
    /// The number in the repository.
    pub number: i64,
    /// Issue or pull request.
    pub kind: IssueKind,
    /// The title.
    pub title: String,
    /// The latest version of the body (user content).
    pub body: String,
    /// The author; `None` when the account is gone.
    pub author: Option<IssueUser>,
    /// Open or closed.
    pub state: IssueState,
    /// While closed: when.
    pub closed_at: Option<Timestamp>,
    /// While closed: by whom (`None` also when the server closed it or the account is gone).
    pub closed_by: Option<IssueUser>,
    /// While closed: why.
    pub state_reason: Option<StateReason>,
    /// The number of comments.
    pub comment_count: u64,
    /// When it was opened.
    pub created_at: Timestamp,
    /// The last change of the issue or its timeline.
    pub updated_at: Timestamp,
    /// The last edit of the title or body; `None` when never edited.
    pub edited_at: Option<Timestamp>,
    /// The position among the pinned issues of the repository (1 to [`PINS_MAX`]); `None`: not pinned
    /// (E10.16).
    pub pin_position: Option<u32>,
    /// Locked: only collaborators may comment or react (E10.16).
    pub locked: bool,
    /// Why it is locked; `None`: no reason given, or not locked.
    pub lock_reason: Option<LockReason>,
    /// The due date; `None`: none (E10.16).
    pub due_at: Option<Timestamp>,
}

impl Issue {
    /// Whether the issue is open and past its due date at `now` (the interfaces pass `Ctx::now()`).
    pub fn is_overdue(&self, now: Timestamp) -> bool {
        self.state == IssueState::Open && self.due_at.is_some_and(|due| due < now)
    }
}

/// A comment of an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Comment {
    /// The id (also the id of its timeline entry).
    pub id: CommentId,
    /// The issue.
    pub issue: IssueId,
    /// The author; `None` when the account is gone.
    pub author: Option<IssueUser>,
    /// The latest version of the text (user content).
    pub body: String,
    /// When it was written.
    pub created_at: Timestamp,
    /// The last change.
    pub updated_at: Timestamp,
    /// The last edit; `None` when never edited.
    pub edited_at: Option<Timestamp>,
}

/// An entry of an issue's timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TimelineEntry {
    /// The id; for a comment also the comment's id.
    pub id: TimelineId,
    /// Who did it; `None`: the server, or an account that is gone.
    pub actor: Option<IssueUser>,
    /// When.
    pub created_at: Timestamp,
    /// What happened.
    #[serde(flatten)]
    pub event: TimelineEvent,
}

/// What a timeline entry records. In JSON the field `kind` names the variant. Later issues add
/// variants (labels, milestones, assignees, references, reviews, ...); clients ignore kinds they do not
/// know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum TimelineEvent {
    /// A comment.
    Comment {
        /// The latest version of the text (user content).
        body: String,
        /// The last change.
        updated_at: Timestamp,
        /// The last edit; `None` when never edited.
        edited_at: Option<Timestamp>,
    },
    /// The issue was closed.
    Closed {
        /// Why.
        reason: StateReason,
    },
    /// The issue was reopened.
    Reopened,
    /// The title changed.
    TitleChanged {
        /// The title before.
        from: String,
        /// The title after.
        to: String,
    },
    /// A label was put on the issue (E10.4).
    LabelAdded {
        /// The name of the label when it was put on.
        label: String,
        /// The repository label; `None` once it is deleted, or for an organization label.
        label_id: Option<LabelId>,
        /// The organization label (E10.21); `None` once it is deleted, or for a repository label.
        organization_label: Option<LabelId>,
    },
    /// A label was taken off the issue (E10.4).
    LabelRemoved {
        /// The name of the label when it was taken off.
        label: String,
        /// The repository label; `None` once it is deleted, or for an organization label.
        label_id: Option<LabelId>,
        /// The organization label (E10.21); `None` once it is deleted, or for a repository label.
        organization_label: Option<LabelId>,
    },
    /// The issue was put into a milestone (E10.5).
    Milestoned {
        /// The title of the milestone when it was set.
        milestone: String,
        /// The milestone; `None` once it is deleted.
        milestone_id: Option<MilestoneId>,
    },
    /// The issue was taken out of a milestone (E10.5).
    Demilestoned {
        /// The title of the milestone when it was taken out.
        milestone: String,
        /// The milestone; `None` once it is deleted.
        milestone_id: Option<MilestoneId>,
    },
    /// A user was assigned (E10.6).
    Assigned {
        /// The assignee; `None` once the account is gone.
        assignee: Option<IssueUser>,
    },
    /// A user was taken off (E10.6).
    Unassigned {
        /// The user; `None` once the account is gone.
        assignee: Option<IssueUser>,
    },
    /// The issue was pinned (E10.16).
    Pinned,
    /// The issue was unpinned (E10.16).
    Unpinned,
    /// The conversation was locked (E10.16).
    Locked {
        /// Why; `None`: no reason given.
        reason: Option<LockReason>,
    },
    /// The conversation was unlocked (E10.16).
    Unlocked,
    /// The due date was set, changed or removed (E10.16).
    DueChanged {
        /// The due date before; `None`: none.
        from: Option<Timestamp>,
        /// The due date after; `None`: removed.
        to: Option<Timestamp>,
    },
    /// The issue was put on a project's board (E21.4).
    ProjectAdded {
        /// The title of the project when it happened.
        project: String,
        /// The project; `None` once it is deleted.
        project_id: Option<ProjectId>,
        /// The title of the column it was put in.
        column: String,
    },
    /// The issue moved to another column of a project (E21.4).
    ProjectMoved {
        /// The title of the project when it happened.
        project: String,
        /// The project; `None` once it is deleted.
        project_id: Option<ProjectId>,
        /// The column before.
        from: String,
        /// The column after.
        to: String,
    },
    /// The issue was taken off a project's board (E21.4).
    ProjectRemoved {
        /// The title of the project when it happened.
        project: String,
        /// The project; `None` once it is deleted.
        project_id: Option<ProjectId>,
        /// The column it was in.
        column: String,
    },
    /// Commits were pushed to the head branch of a pull request (E11.1, E11.6).
    PullPushed {
        /// The head commit before the push.
        from: String,
        /// The head commit after the push.
        to: String,
        /// How many commits the push added.
        commits: u64,
    },
    /// The head branch of a pull request was rewritten: the old head is not an ancestor of the new one
    /// (E11.6).
    PullForcePushed {
        /// The head commit before.
        from: String,
        /// The head commit after.
        to: String,
    },
    /// The head branch of a pull request was deleted; the pull request keeps its last head (E11.1).
    PullHeadDeleted {
        /// The branch.
        branch: String,
    },
    /// The head branch of a pull request was made again (E11.1).
    PullHeadRestored {
        /// The branch.
        branch: String,
    },
    /// The base branch of a pull request was changed (E11.2).
    PullBaseChanged {
        /// The base branch before.
        from: String,
        /// The base branch after.
        to: String,
    },
    /// An administrator merged a pull request past the blockers of the protection rules (E11.18); the
    /// codes of the blockers that were overridden.
    PullMergeOverridden {
        /// The blocker codes (`approvals_required`, `status_failed`, ...).
        blockers: Vec<String>,
    },
    /// A pull request was merged (E11.4, E11.5).
    PullMerged {
        /// The style: `merge`, `squash`, `rebase`, `fast_forward_only`, or `manual` (found merged after a
        /// push to the base branch).
        style: String,
        /// The commit that holds the work on the base branch.
        commit: String,
    },
    /// A review was submitted (E11.9), with the inline threads it started or answered and the code they
    /// were about (E11.8).
    ReviewSubmitted {
        /// The review; `None` once it is deleted.
        review: Option<cove_store::ids::ReviewId>,
        /// The verdict.
        state: crate::pulls::ReviewState,
        /// The text of the review (user content).
        body: String,
        /// The head commit the review is about.
        commit: String,
        /// The review was dismissed since.
        dismissed: bool,
        /// The inline threads with this review's comments.
        threads: Vec<crate::pulls::TimelineThread>,
    },
    /// A review was dismissed by a maintainer, or because a push made an approval stale (E11.9).
    ReviewDismissed {
        /// The review; `None` once it is deleted.
        review: Option<cove_store::ids::ReviewId>,
        /// Whose review it was.
        reviewer: Option<IssueUser>,
        /// The maintainer's message (user content); empty for a stale approval.
        message: String,
        /// Why.
        reason: crate::pulls::DismissReason,
    },
    /// A reply to an inline thread, published outside a review (E11.8).
    ReviewReply {
        /// The thread with the reply as its only comment.
        thread: Option<crate::pulls::TimelineThread>,
    },
    /// A review was requested (E11.10).
    ReviewRequested {
        /// The requested user, for a user request.
        reviewer: Option<IssueUser>,
        /// The name of the requested team, for a team request.
        team: Option<String>,
    },
    /// A review request was taken back (E11.10).
    ReviewRequestRemoved {
        /// The user, for a user request.
        reviewer: Option<IssueUser>,
        /// The name of the team, for a team request.
        team: Option<String>,
    },
    /// A pull request was turned into a draft (E11.2).
    PullConvertedToDraft,
    /// A draft pull request was marked ready for review (E11.2).
    PullReadyForReview,
    /// Another issue or pull request mentions this one (`#123`, `owner/repo#123`; see `references.rs`).
    /// Only shown to actors who may read the source.
    Referenced {
        /// Where the mention is.
        source: ReferenceSource,
    },
    /// A pushed commit mentions this issue (E10.8). Only shown to actors who may read the code of the
    /// commit's repository.
    CommitReferenced {
        /// The owner of the repository the commit is in.
        owner: String,
        /// The repository the commit is in.
        repository: String,
        /// The commit id (hex).
        commit: String,
        /// The first line of the commit message (user content).
        summary: String,
        /// What the push did to the issue.
        action: CommitAction,
    },
}

/// What a pushed commit did to the issue it mentions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CommitAction {
    /// Only mentioned it (any branch, or no keyword).
    Reference,
    /// Closed it (a closing keyword on the default branch; the issue has its own `closed` entry unless it
    /// was closed before).
    Close,
    /// Reopened it (a reopen keyword on the default branch).
    Reopen,
}

/// The issue or pull request that mentions another one, and where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReferenceSource {
    /// The issue.
    pub issue: IssueId,
    /// The name of the owner of its repository.
    pub owner: String,
    /// The name of its repository.
    pub repository: String,
    /// Its number.
    pub number: i64,
    /// Issue or pull request.
    pub kind: IssueKind,
    /// Its title.
    pub title: String,
    /// The comment that mentions; `None`: the body.
    pub comment: Option<CommentId>,
}

/// The stored kinds of [`TimelineEvent`].
pub(crate) mod kinds {
    pub(super) const COMMENT: &str = "comment";
    pub(super) const CLOSED: &str = "closed";
    pub(super) const REOPENED: &str = "reopened";
    pub(super) const TITLE_CHANGED: &str = "title_changed";
    pub(super) const LABEL_ADDED: &str = "label_added";
    pub(super) const LABEL_REMOVED: &str = "label_removed";
    pub(super) const MILESTONED: &str = "milestoned";
    pub(super) const DEMILESTONED: &str = "demilestoned";
    pub(super) const ASSIGNED: &str = "assigned";
    pub(super) const UNASSIGNED: &str = "unassigned";
    pub(super) const REFERENCED: &str = "referenced";
    pub(super) const COMMIT_REFERENCED: &str = "commit_referenced";
    pub(super) const PINNED: &str = "pinned";
    pub(super) const UNPINNED: &str = "unpinned";
    pub(super) const LOCKED: &str = "locked";
    pub(super) const UNLOCKED: &str = "unlocked";
    pub(super) const DUE_CHANGED: &str = "due_changed";
    pub(crate) const PROJECT_ADDED: &str = "project_added";
    pub(crate) const PROJECT_MOVED: &str = "project_moved";
    pub(crate) const PROJECT_REMOVED: &str = "project_removed";
    pub(crate) const PULL_PUSHED: &str = "pull_pushed";
    pub(crate) const PULL_FORCE_PUSHED: &str = "pull_force_pushed";
    pub(crate) const PULL_HEAD_DELETED: &str = "pull_head_deleted";
    pub(crate) const PULL_HEAD_RESTORED: &str = "pull_head_restored";
    pub(crate) const PULL_BASE_CHANGED: &str = "pull_base_changed";
    pub(crate) const PULL_MERGED: &str = "pull_merged";
    pub(crate) const PULL_MERGE_OVERRIDDEN: &str = "pull_merge_overridden";
    pub(crate) const PULL_CONVERTED_TO_DRAFT: &str = "pull_converted_to_draft";
    pub(crate) const PULL_READY_FOR_REVIEW: &str = "pull_ready_for_review";
    pub(crate) const REVIEW_SUBMITTED: &str = "review_submitted";
    pub(crate) const REVIEW_DISMISSED: &str = "review_dismissed";
    pub(crate) const REVIEW_REPLY: &str = "review_reply";
    pub(crate) const REVIEW_REQUESTED: &str = "review_requested";
    pub(crate) const REVIEW_REQUEST_REMOVED: &str = "review_request_removed";
}

/// A version of an edited body or comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ContentVersion {
    /// The id of the version (for [`delete_content_version`]).
    pub id: i64,
    /// Who wrote this version; `None`: the server, or an account that is gone.
    pub editor: Option<IssueUser>,
    /// The text.
    pub body: String,
    /// When it was written.
    pub created_at: Timestamp,
}

/// Input of [`create_issue`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateIssue {
    /// The repository.
    pub repo: RepoRef,
    /// The title: 1 to 255 characters after trimming, on one line.
    pub title: String,
    /// The body: at most 65,536 characters; may be empty.
    #[serde(default)]
    pub body: String,
}

/// Input of [`update_issue`]: the fields to change.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UpdateIssue {
    /// The issue.
    pub issue: IssueRef,
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new body.
    #[serde(default)]
    pub body: Option<String>,
}

/// Input of [`create_comment`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CreateComment {
    /// The issue.
    pub issue: IssueRef,
    /// The text: not empty, at most 65,536 characters.
    pub body: String,
}

/// Input of [`edit_comment`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct EditComment {
    /// The issue.
    pub issue: IssueRef,
    /// The comment.
    pub comment: CommentId,
    /// The new text: not empty, at most 65,536 characters.
    pub body: String,
}

// ---------------------------------------------------------------------------------------------------
// Validation

/// A title: trimmed, 1 to [`TITLE_MAX_LEN`] characters, no control characters (one line).
fn check_title(title: &str) -> Result<(), &'static str> {
    if title.is_empty() {
        Err(codes::REQUIRED)
    } else if title.chars().count() > TITLE_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if title.chars().any(char::is_control) {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// A body: at most [`BODY_MAX_LEN`] characters, no NUL (which PostgreSQL text cannot hold).
pub(crate) fn check_body(body: &str) -> Result<(), &'static str> {
    if body.chars().count() > BODY_MAX_LEN {
        Err(codes::TOO_LONG)
    } else if body.contains('\0') {
        Err(codes::INVALID)
    } else {
        Ok(())
    }
}

/// A comment: a body that is not blank.
fn check_comment(body: &str) -> Result<(), &'static str> {
    if body.trim().is_empty() {
        Err(codes::REQUIRED)
    } else {
        check_body(body)
    }
}

// ---------------------------------------------------------------------------------------------------
// Loading and output

/// The repository `repo` checked for reading the issues unit, inside a command.
async fn authorize_repo(
    uow: &mut UnitOfWork,
    resolver: &mut Resolver<'_>,
    repo: &RepoRef,
) -> Result<Authorized, Error> {
    let row = resolver.load(Db::Tx(uow.tx()), repo).await?;
    resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::read(Unit::Issues))
        .await
}

/// The repository `repo` checked for organizing its issues (labels, milestones): whoever writes the
/// issues unit (`policy::organize`), inside a command.
async fn authorize_organize(
    uow: &mut UnitOfWork,
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
) -> Result<Authorized, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let granted = authorize_repo(uow, &mut resolver, repo).await?;
    policy::organize(actor, &granted, Unit::Issues)?;
    Ok(granted)
}

/// The issue `issue` names and its repository checked for reading the unit of the issue's kind, inside a
/// command. A repository that may not be read, a unit switched off, a number that does not exist: all
/// `NotFound` (or the refusal of the repository).
pub(crate) async fn load_issue(
    uow: &mut UnitOfWork,
    resolver: &mut Resolver<'_>,
    issue: &IssueRef,
) -> Result<(Authorized, IssueRow, IssueKind), Error> {
    let row = resolver.load(Db::Tx(uow.tx()), &issue.repo).await?;
    let found = match &row {
        Some(repo) if issue.number > 0 => store::get_by_number(uow.tx(), repo.id, issue.number).await?,
        _ => None,
    };
    finish_load(resolver, Db::Tx(uow.tx()), row, found).await
}

/// [`load_issue`] for queries, on the reader pool.
pub(crate) async fn read_issue(
    ctx: &Ctx,
    resolver: &mut Resolver<'_>,
    issue: &IssueRef,
) -> Result<(Authorized, IssueRow, IssueKind), Error> {
    let row = resolver.load(Db::Reader(ctx.store()), &issue.repo).await?;
    let found = match &row {
        Some(repo) if issue.number > 0 => {
            store::get_by_number(ctx.store().reader(), repo.id, issue.number).await?
        }
        _ => None,
    };
    finish_load(resolver, Db::Reader(ctx.store()), row, found).await
}

/// Checks the repository for the unit of the issue's kind (the issues unit when there is no issue, so a
/// missing number is only revealed to those who may read issues).
async fn finish_load(
    resolver: &mut Resolver<'_>,
    db: Db<'_>,
    row: Option<repo_store::RepoRow>,
    found: Option<IssueRow>,
) -> Result<(Authorized, IssueRow, IssueKind), Error> {
    let kind = found
        .as_ref()
        .map(|issue| IssueKind::from_db(&issue.kind))
        .transpose()?;
    let unit = kind.unwrap_or(IssueKind::Issue).unit();
    let granted = resolver.authorize(db, row, Wanted::read(unit)).await?;
    match (found, kind) {
        (Some(issue), Some(kind)) => Ok((granted, issue, kind)),
        _ => Err(Error::NotFound),
    }
}

/// Whether the conversation of the issue is locked (E10.16).
fn is_locked(row: &IssueRow) -> bool {
    row.is_locked
}

pub(crate) fn issue_from_row(row: IssueRow) -> Result<Issue, Error> {
    Ok(Issue {
        id: row.id,
        repository: row.repository_id,
        number: row.number,
        kind: IssueKind::from_db(&row.kind)?,
        title: row.title,
        body: row.body,
        author: IssueUser::of(row.author_id, row.author_name, row.author_display_name),
        state: if row.is_closed {
            IssueState::Closed
        } else {
            IssueState::Open
        },
        closed_at: row.closed_at,
        closed_by: IssueUser::of(row.closed_by_id, row.closed_by_name, row.closed_by_display_name),
        state_reason: row
            .state_reason
            .as_deref()
            .map(StateReason::from_db)
            .transpose()?,
        comment_count: u64::try_from(row.comment_count).unwrap_or(0),
        created_at: row.created_at,
        updated_at: row.updated_at,
        edited_at: row.edited_at,
        pin_position: row.pin_position.and_then(|position| u32::try_from(position).ok()),
        locked: row.is_locked,
        lock_reason: row.lock_reason.as_deref().map(LockReason::from_db).transpose()?,
        due_at: row.due_at,
    })
}

fn entry_from_row(row: TimelineRow) -> Result<TimelineEntry, Error> {
    let event = match row.kind.as_str() {
        kinds::COMMENT => TimelineEvent::Comment {
            body: row.body,
            updated_at: row.updated_at,
            edited_at: row.edited_at,
        },
        kinds::CLOSED => TimelineEvent::Closed {
            reason: StateReason::from_db(row.new_value.as_deref().unwrap_or("completed"))?,
        },
        kinds::REOPENED => TimelineEvent::Reopened,
        kinds::TITLE_CHANGED => TimelineEvent::TitleChanged {
            from: row.old_value.unwrap_or_default(),
            to: row.new_value.unwrap_or_default(),
        },
        kinds::LABEL_ADDED => TimelineEvent::LabelAdded {
            label: row.new_value.unwrap_or_default(),
            label_id: row.label_id,
            organization_label: row.org_label_id,
        },
        kinds::LABEL_REMOVED => TimelineEvent::LabelRemoved {
            label: row.new_value.unwrap_or_default(),
            label_id: row.label_id,
            organization_label: row.org_label_id,
        },
        kinds::MILESTONED => TimelineEvent::Milestoned {
            milestone: row.new_value.unwrap_or_default(),
            milestone_id: row.milestone_id,
        },
        kinds::DEMILESTONED => TimelineEvent::Demilestoned {
            milestone: row.new_value.unwrap_or_default(),
            milestone_id: row.milestone_id,
        },
        kinds::ASSIGNED => TimelineEvent::Assigned {
            assignee: IssueUser::of(row.subject_user_id, row.subject_name, row.subject_display_name),
        },
        kinds::UNASSIGNED => TimelineEvent::Unassigned {
            assignee: IssueUser::of(row.subject_user_id, row.subject_name, row.subject_display_name),
        },
        kinds::PINNED => TimelineEvent::Pinned,
        kinds::UNPINNED => TimelineEvent::Unpinned,
        kinds::LOCKED => TimelineEvent::Locked {
            reason: row.new_value.as_deref().map(LockReason::from_db).transpose()?,
        },
        kinds::UNLOCKED => TimelineEvent::Unlocked,
        kinds::PROJECT_ADDED => TimelineEvent::ProjectAdded {
            project: row.project_title.unwrap_or_default(),
            project_id: row.project_id,
            column: row.new_value.unwrap_or_default(),
        },
        kinds::PROJECT_MOVED => TimelineEvent::ProjectMoved {
            project: row.project_title.unwrap_or_default(),
            project_id: row.project_id,
            from: row.old_value.unwrap_or_default(),
            to: row.new_value.unwrap_or_default(),
        },
        kinds::PROJECT_REMOVED => TimelineEvent::ProjectRemoved {
            project: row.project_title.unwrap_or_default(),
            project_id: row.project_id,
            column: row.old_value.unwrap_or_default(),
        },
        kinds::DUE_CHANGED => TimelineEvent::DueChanged {
            from: flags::parse_time(row.old_value.as_deref()),
            to: flags::parse_time(row.new_value.as_deref()),
        },
        kinds::PULL_PUSHED => TimelineEvent::PullPushed {
            from: row.old_value.unwrap_or_default(),
            to: row.new_value.unwrap_or_default(),
            commits: row.commit_count.and_then(|n| u64::try_from(n).ok()).unwrap_or(0),
        },
        kinds::PULL_FORCE_PUSHED => TimelineEvent::PullForcePushed {
            from: row.old_value.unwrap_or_default(),
            to: row.new_value.unwrap_or_default(),
        },
        kinds::PULL_HEAD_DELETED => TimelineEvent::PullHeadDeleted {
            branch: row.old_value.unwrap_or_default(),
        },
        kinds::PULL_HEAD_RESTORED => TimelineEvent::PullHeadRestored {
            branch: row.new_value.unwrap_or_default(),
        },
        kinds::PULL_BASE_CHANGED => TimelineEvent::PullBaseChanged {
            from: row.old_value.unwrap_or_default(),
            to: row.new_value.unwrap_or_default(),
        },
        kinds::PULL_MERGED => TimelineEvent::PullMerged {
            style: row.old_value.unwrap_or_default(),
            commit: row.new_value.unwrap_or_default(),
        },
        kinds::PULL_MERGE_OVERRIDDEN => TimelineEvent::PullMergeOverridden {
            blockers: row
                .new_value
                .unwrap_or_default()
                .split(',')
                .filter(|b| !b.is_empty())
                .map(str::to_owned)
                .collect(),
        },
        kinds::PULL_CONVERTED_TO_DRAFT => TimelineEvent::PullConvertedToDraft,
        kinds::PULL_READY_FOR_REVIEW => TimelineEvent::PullReadyForReview,
        kinds::REVIEW_DISMISSED => TimelineEvent::ReviewDismissed {
            review: row.review_id,
            reviewer: IssueUser::of(row.subject_user_id, row.subject_name, row.subject_display_name),
            message: row.body,
            reason: row.new_value.as_deref().map_or(
                crate::pulls::DismissReason::Manual,
                crate::pulls::DismissReason::from_db,
            ),
        },
        kinds::REVIEW_REQUESTED => TimelineEvent::ReviewRequested {
            reviewer: IssueUser::of(row.subject_user_id, row.subject_name, row.subject_display_name),
            team: row.new_value,
        },
        kinds::REVIEW_REQUEST_REMOVED => TimelineEvent::ReviewRequestRemoved {
            reviewer: IssueUser::of(row.subject_user_id, row.subject_name, row.subject_display_name),
            team: row.new_value,
        },
        // Built by `list_timeline`, which knows the sources and who may see them.
        kinds::REFERENCED | kinds::COMMIT_REFERENCED => return Err(Error::Internal),
        // Built by `list_timeline` from the review tables.
        kinds::REVIEW_SUBMITTED | kinds::REVIEW_REPLY => return Err(Error::Internal),
        other => {
            tracing::error!(kind = other, "unknown timeline kind in the database");
            return Err(Error::Internal);
        }
    };
    Ok(TimelineEntry {
        id: row.id,
        actor: IssueUser::of(row.actor_id, row.actor_name, row.actor_display_name),
        created_at: row.created_at,
        event,
    })
}

fn comment_from_row(row: TimelineRow) -> Comment {
    Comment {
        id: row.id,
        issue: row.issue_id,
        author: IssueUser::of(row.actor_id, row.actor_name, row.actor_display_name),
        body: row.body,
        created_at: row.created_at,
        updated_at: row.updated_at,
        edited_at: row.edited_at,
    }
}

fn version_from_row(row: VersionRow) -> ContentVersion {
    ContentVersion {
        id: row.id,
        editor: IssueUser::of(row.editor_id, row.editor_name, row.editor_display_name),
        body: row.body,
        created_at: row.created_at,
    }
}

/// The issue as stored now, inside the command (after its changes).
async fn reload(uow: &mut UnitOfWork, repo: RepoId, number: i64) -> Result<Issue, Error> {
    let row = store::get_by_number(uow.tx(), repo, number)
        .await?
        .ok_or(Error::Internal)?;
    issue_from_row(row)
}

/// Stores the new version of an edited content; on its first edit the original first.
async fn keep_version(
    uow: &mut UnitOfWork,
    issue: IssueId,
    comment: Option<CommentId>,
    original: (&str, Option<UserId>, Timestamp),
    new: (&str, Option<UserId>),
) -> Result<(), Error> {
    let now = uow.now();
    if !store::has_versions(uow.tx(), issue, comment).await? {
        let (body, editor_id, created_at) = original;
        store::insert_version(
            uow.tx(),
            &NewVersion {
                issue_id: issue,
                comment_id: comment,
                editor_id,
                body,
                created_at,
            },
        )
        .await?;
    }
    store::insert_version(
        uow.tx(),
        &NewVersion {
            issue_id: issue,
            comment_id: comment,
            editor_id: new.1,
            body: new.0,
            created_at: now,
        },
    )
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Issues

/// Opens an issue in a repository. Every signed-in user who may read the issues may open one.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository, `policy.rs`); `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`]; `Invalid` on `title` (`required`, `too_long`, `invalid`) and `body`
/// (`too_long`, `invalid`). Publishes [`Event::IssueOpened`].
pub async fn create_issue(ctx: &Ctx, actor: &Actor, input: CreateIssue) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let granted = authorize_repo(&mut uow, &mut resolver, &input.repo).await?;
    let author = policy::participate(actor, &granted, Unit::Issues)?;
    let title = input.title.trim();
    let mut v = Validation::new();
    v.check("title", check_title(title));
    v.check("body", check_body(&input.body));
    v.finish()?;

    let repo = granted.row().id;
    let now = uow.now();
    let number = store::next_number(uow.tx(), repo).await?;
    let id = store::insert(
        uow.tx(),
        &NewIssue {
            repository_id: repo,
            number,
            kind: IssueKind::Issue.as_db(),
            title,
            body: &input.body,
            author_id: Some(author),
            now,
        },
    )
    .await?;
    uow.publish(Event::IssueOpened(IssueChange::new(repo, id, number)));
    mentions::record_mentions(
        &mut uow,
        granted.row(),
        &mentions::Text {
            issue: id,
            number,
            unit: Unit::Issues,
            comment: None,
            text: &input.body,
            author: Some(author),
            replace: false,
        },
    )
    .await?;
    if input.body.contains('#') {
        let row = store::get_by_number(uow.tx(), repo, number)
            .await?
            .ok_or(Error::Internal)?;
        references::sync(&mut uow, &mut resolver, actor, &row, None, &input.body).await?;
    }
    let issue = reload(&mut uow, repo, number).await?;
    uow.commit().await?;
    Ok(issue)
}

/// Opens a numbered item of `kind` (an issue or a pull request) inside a command: the number, the row,
/// [`Event::IssueOpened`], mentions and references. The caller has authorized the repository for the
/// unit of `kind` (`granted`) and made its own checks; title and body are validated here (`Invalid` on
/// `title` and `body`), the permission to open ([`policy::participate`]) too. Used by pull requests
/// (`crate::pulls`), which add their own row after it.
pub(crate) async fn open_item(
    uow: &mut UnitOfWork,
    resolver: &mut Resolver<'_>,
    actor: &Actor,
    granted: &Authorized,
    kind: IssueKind,
    title: &str,
    body: &str,
) -> Result<IssueRow, Error> {
    let author = policy::participate(actor, granted, kind.unit())?;
    let title = title.trim();
    let mut v = Validation::new();
    v.check("title", check_title(title));
    v.check("body", check_body(body));
    v.finish()?;
    let repo = granted.row().id;
    let now = uow.now();
    let number = store::next_number(uow.tx(), repo).await?;
    let id = store::insert(
        uow.tx(),
        &NewIssue {
            repository_id: repo,
            number,
            kind: kind.as_db(),
            title,
            body,
            author_id: Some(author),
            now,
        },
    )
    .await?;
    uow.publish(Event::IssueOpened(IssueChange::new(repo, id, number)));
    mentions::record_mentions(
        uow,
        granted.row(),
        &mentions::Text {
            issue: id,
            number,
            unit: kind.unit(),
            comment: None,
            text: body,
            author: Some(author),
            replace: false,
        },
    )
    .await?;
    let row = store::get_by_number(uow.tx(), repo, number)
        .await?
        .ok_or(Error::Internal)?;
    if body.contains('#') {
        references::sync(uow, resolver, actor, &row, None, body).await?;
    }
    Ok(row)
}

/// The issue `issue` names.
///
/// Errors: `NotFound` (also for a number that does not exist), `Unauthenticated`, `Forbidden`.
pub async fn get_issue(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Issue, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    issue_from_row(row)
}

/// Changes the title and/or the body of an issue: its author or a writer. A changed title is recorded in
/// the timeline; a changed body keeps its earlier version. Fields equal to the stored ones change nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`];
/// `Invalid` on `title` and `body` as for [`create_issue`]. Publishes [`Event::IssueEdited`] when
/// something changed.
pub async fn update_issue(ctx: &Ctx, actor: &Actor, input: UpdateIssue) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    policy::change(actor, &granted, kind.unit(), row.author_id)?;
    let title = input.title.as_deref().map(str::trim);
    let mut v = Validation::new();
    if let Some(title) = title {
        v.check("title", check_title(title));
    }
    if let Some(body) = &input.body {
        v.check("body", check_body(body));
    }
    v.finish()?;

    let new_title = title.filter(|title| *title != row.title);
    let new_body = input.body.as_deref().filter(|body| *body != row.body);
    let mut changed = Vec::new();
    if new_title.is_some() {
        changed.push("title");
    }
    if new_body.is_some() {
        changed.push("body");
    }
    if changed.is_empty() {
        return issue_from_row(row);
    }
    let now = uow.now();
    let editor = actor.user_id();
    if let Some(body) = new_body {
        keep_version(
            &mut uow,
            row.id,
            None,
            (&row.body, row.author_id, row.created_at),
            (body, editor),
        )
        .await?;
    }
    if let Some(title) = new_title {
        store::insert_entry(
            uow.tx(),
            &NewEntry {
                issue_id: row.id,
                kind: kinds::TITLE_CHANGED,
                actor_id: editor,
                body: "",
                old_value: Some(&row.title),
                new_value: Some(title),
                now,
            },
        )
        .await?;
    }
    store::update_content(
        uow.tx(),
        row.id,
        new_title.unwrap_or(&row.title),
        new_body.unwrap_or(&row.body),
        now,
    )
    .await?;
    if let Some(body) = new_body {
        mentions::record_mentions(
            &mut uow,
            granted.row(),
            &mentions::Text {
                issue: row.id,
                number: row.number,
                unit: kind.unit(),
                comment: None,
                text: body,
                author: editor,
                replace: true,
            },
        )
        .await?;
        references::sync(&mut uow, &mut resolver, actor, &row, None, body).await?;
    }
    let change = IssueChange::new(row.repository_id, row.id, row.number);
    uow.publish(Event::IssueEdited(IssueEdited::new(change, changed)));
    let issue = reload(&mut uow, row.repository_id, row.number).await?;
    uow.commit().await?;
    Ok(issue)
}

/// Closes an issue for `reason`: its author or a writer. Closing a closed issue changes nothing (also
/// not its reason).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes [`Event::IssueClosed`] when it was open.
pub async fn close_issue(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    reason: StateReason,
) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::change(actor, &granted, kind.unit(), row.author_id)?;
    if row.is_closed {
        return issue_from_row(row);
    }
    dependencies::ensure_closable(&mut uow, &row).await?;
    let now = uow.now();
    let by = actor.user_id();
    store::set_state(
        uow.tx(),
        row.id,
        store::IssueState::Closed {
            by,
            reason: reason.as_db(),
        },
        now,
    )
    .await?;
    store::insert_entry(
        uow.tx(),
        &NewEntry {
            issue_id: row.id,
            kind: kinds::CLOSED,
            actor_id: by,
            body: "",
            old_value: None,
            new_value: Some(reason.as_db()),
            now,
        },
    )
    .await?;
    let change = IssueChange::new(row.repository_id, row.id, row.number);
    uow.publish(Event::IssueClosed(IssueClosed::new(change, reason)));
    let issue = reload(&mut uow, row.repository_id, row.number).await?;
    uow.commit().await?;
    Ok(issue)
}

/// Reopens a closed issue: its author or a writer. Reopening an open issue changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes [`Event::IssueReopened`] when it was closed.
pub async fn reopen_issue(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Issue, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::change(actor, &granted, kind.unit(), row.author_id)?;
    if !row.is_closed {
        return issue_from_row(row);
    }
    let now = uow.now();
    store::set_state(uow.tx(), row.id, store::IssueState::Open, now).await?;
    store::insert_entry(
        uow.tx(),
        &NewEntry {
            issue_id: row.id,
            kind: kinds::REOPENED,
            actor_id: actor.user_id(),
            body: "",
            old_value: None,
            new_value: None,
            now,
        },
    )
    .await?;
    let change = IssueChange::new(row.repository_id, row.id, row.number);
    uow.publish(Event::IssueReopened(change));
    let issue = reload(&mut uow, row.repository_id, row.number).await?;
    uow.commit().await?;
    Ok(issue)
}

// ---------------------------------------------------------------------------------------------------
// Comments

/// Comments on an issue. Every signed-in user who may read the issue may comment, also on a closed one;
/// while the conversation is locked (E10.16) only collaborators may.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`] and
/// [`codes::CONVERSATION_LOCKED`]; `Invalid` on `body` (`required`, `too_long`, `invalid`). Publishes
/// [`Event::IssueCommentCreated`].
pub async fn create_comment(ctx: &Ctx, actor: &Actor, input: CreateComment) -> Result<Comment, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    let author = policy::take_part(actor, &granted, kind.unit(), is_locked(&row))?;
    let mut v = Validation::new();
    v.check("body", check_comment(&input.body));
    v.finish()?;
    let now = uow.now();
    let id = store::insert_entry(
        uow.tx(),
        &NewEntry {
            issue_id: row.id,
            kind: kinds::COMMENT,
            actor_id: Some(author),
            body: &input.body,
            old_value: None,
            new_value: None,
            now,
        },
    )
    .await?;
    store::touch(uow.tx(), row.id, 1, now).await?;
    if input.body.contains('#') {
        references::sync(&mut uow, &mut resolver, actor, &row, Some(id), &input.body).await?;
    }
    let change = IssueChange::new(row.repository_id, row.id, row.number);
    uow.publish(Event::IssueCommentCreated(IssueCommentChange::new(change, id)));
    mentions::record_mentions(
        &mut uow,
        granted.row(),
        &mentions::Text {
            issue: row.id,
            number: row.number,
            unit: kind.unit(),
            comment: Some(id),
            text: &input.body,
            author: Some(author),
            replace: false,
        },
    )
    .await?;
    let comment = load_comment(&mut uow, row.id, id).await?;
    uow.commit().await?;
    Ok(comment)
}

/// The comment `id` of the issue `issue` (an entry of another kind is no comment: `NotFound`).
async fn load_comment_row(uow: &mut UnitOfWork, issue: IssueId, id: CommentId) -> Result<TimelineRow, Error> {
    store::get_entry(uow.tx(), issue, id)
        .await?
        .filter(|entry| entry.kind == kinds::COMMENT)
        .ok_or(Error::NotFound)
}

async fn load_comment(uow: &mut UnitOfWork, issue: IssueId, id: CommentId) -> Result<Comment, Error> {
    load_comment_row(uow, issue, id).await.map(comment_from_row)
}

/// Changes the text of a comment: its author or a writer. The earlier version is kept; the same text
/// again changes nothing.
///
/// Errors: `NotFound` (also a comment of another issue), `Unauthenticated`, `Forbidden`; `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`]; `Invalid` on `body` as for [`create_comment`]. Publishes
/// [`Event::IssueCommentEdited`] when the text changed.
pub async fn edit_comment(ctx: &Ctx, actor: &Actor, input: EditComment) -> Result<Comment, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, issue, kind) = load_issue(&mut uow, &mut resolver, &input.issue).await?;
    let comment = load_comment_row(&mut uow, issue.id, input.comment).await?;
    policy::change(actor, &granted, kind.unit(), comment.actor_id)?;
    let mut v = Validation::new();
    v.check("body", check_comment(&input.body));
    v.finish()?;
    if input.body == comment.body {
        return Ok(comment_from_row(comment));
    }
    let now = uow.now();
    keep_version(
        &mut uow,
        issue.id,
        Some(comment.id),
        (&comment.body, comment.actor_id, comment.created_at),
        (&input.body, actor.user_id()),
    )
    .await?;
    store::update_comment(uow.tx(), comment.id, &input.body, now).await?;
    store::touch(uow.tx(), issue.id, 0, now).await?;
    mentions::record_mentions(
        &mut uow,
        granted.row(),
        &mentions::Text {
            issue: issue.id,
            number: issue.number,
            unit: kind.unit(),
            comment: Some(comment.id),
            text: &input.body,
            author: actor.user_id(),
            replace: true,
        },
    )
    .await?;
    references::sync(
        &mut uow,
        &mut resolver,
        actor,
        &issue,
        Some(comment.id),
        &input.body,
    )
    .await?;
    let change = IssueChange::new(issue.repository_id, issue.id, issue.number);
    uow.publish(Event::IssueCommentEdited(IssueCommentChange::new(
        change, comment.id,
    )));
    let edited = load_comment(&mut uow, issue.id, comment.id).await?;
    uow.commit().await?;
    Ok(edited)
}

/// Deletes a comment: its author or a writer. Its timeline entry and its versions go with it; the rest
/// of the timeline stays as it was.
///
/// Errors: `NotFound` (also a comment of another issue), `Unauthenticated`, `Forbidden`; `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`]. Publishes [`Event::IssueCommentDeleted`].
pub async fn delete_comment(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    comment: CommentId,
) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, issue, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    let comment = load_comment_row(&mut uow, issue.id, comment).await?;
    policy::change(actor, &granted, kind.unit(), comment.actor_id)?;
    let now = uow.now();
    store::delete_entry(uow.tx(), comment.id).await?;
    store::touch(uow.tx(), issue.id, -1, now).await?;
    let change = IssueChange::new(issue.repository_id, issue.id, issue.number);
    uow.publish(Event::IssueCommentDeleted(IssueCommentChange::new(
        change, comment.id,
    )));
    uow.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------
// Lists

/// The timeline of an issue, oldest first (by time, then id), one page at a time.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_timeline(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    page: PageRequest,
) -> Result<Page<TimelineEntry>, Error> {
    let after: Option<(Timestamp, TimelineId)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TIMELINE_LIST))
        .transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let limit = page.limit();
    let rows = store::list_timeline(
        ctx.store().reader(),
        &ListTimeline {
            issue_id: row.id,
            after,
            limit: limit + 1,
        },
    )
    .await?;
    let sources = references::visible_sources(ctx, &mut resolver, &rows).await?;
    let commit_repos = commit_refs::visible_repositories(ctx, &mut resolver, &rows).await?;
    let reviews = crate::pulls::timeline_details(ctx, &rows).await?;
    // Entries the actor may not see stay out of the page but still count for its position, so the
    // cursors and the end of the list are those of the unfiltered timeline (a page may be short).
    let items = rows
        .into_iter()
        .map(|row| {
            let key = (row.created_at, row.id);
            let entry = if row.kind == kinds::REFERENCED {
                references::referenced_entry(row, &sources)
            } else if row.kind == kinds::COMMIT_REFERENCED {
                Ok(commit_refs::entry(row, &commit_repos))
            } else if row.kind == kinds::REVIEW_SUBMITTED || row.kind == kinds::REVIEW_REPLY {
                reviews.entry(row).map(Some)
            } else {
                entry_from_row(row).map(Some)
            };
            entry.map(|entry| (key, entry))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let page = Page::from_probe(
        items,
        limit,
        |(key, _)| Cursor::encode(TIMELINE_LIST, key),
        |(_, item)| item,
    );
    Ok(Page {
        items: page.items.into_iter().flatten().collect(),
        next_cursor: page.next_cursor,
    })
}

/// The stored versions of the body of an issue (`comment` `None`) or of one of its comments, newest
/// first, one page at a time. Content never edited has none (its current text is the only version).
///
/// Errors: `NotFound` (also a comment of another issue), `Unauthenticated`, `Forbidden`; `Invalid` on
/// `cursor`.
pub async fn list_content_versions(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    comment: Option<CommentId>,
    page: PageRequest,
) -> Result<Page<ContentVersion>, Error> {
    let before: Option<(Timestamp, i64)> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(VERSIONS_LIST))
        .transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    if let Some(comment) = comment {
        store::get_entry(ctx.store().reader(), row.id, comment)
            .await?
            .filter(|entry| entry.kind == kinds::COMMENT)
            .ok_or(Error::NotFound)?;
    }
    let limit = page.limit();
    let rows = store::list_versions(
        ctx.store().reader(),
        &ListVersions {
            issue_id: row.id,
            comment_id: comment,
            before,
            limit: limit + 1,
        },
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(VERSIONS_LIST, &(row.created_at, row.id)),
        version_from_row,
    ))
}

/// The most participants [`list_participants`] returns.
pub const PARTICIPANTS_MAX: u32 = 100;

/// The users who took part in an issue: its author and everyone who commented, in the order of their
/// first contribution (the author first), at most [`PARTICIPANTS_MAX`]. Accounts that are gone are left
/// out. Whoever may read the issue may ask.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`.
pub async fn list_participants(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<Vec<IssueUser>, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let rows = store::list_participants(ctx.store().reader(), row.id, PARTICIPANTS_MAX).await?;
    Ok(rows
        .into_iter()
        .map(|user| IssueUser {
            id: user.id,
            name: user.name,
            display_name: user.display_name,
        })
        .collect())
}

// ---------------------------------------------------------------------------------------------------
// The unit switch

/// Whether the issues unit of a repository is on. Whoever may see the repository may ask.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository).
pub async fn issues_enabled(ctx: &Ctx, actor: &Actor, repo: RepoRef) -> Result<bool, Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::REPOSITORY)
        .await?;
    Ok(granted.row().issues_enabled)
}

/// Switches the issues unit of a repository on or off (admins of the repository; also while archived).
/// Off, every issue service answers `NotFound` for it; the issues stay stored. Setting the current state
/// changes nothing.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` (of the repository). Publishes
/// [`Event::RepositoryUpdated`] with `issues_enabled` when it changed.
pub async fn set_issues_enabled(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    enabled: bool,
) -> Result<bool, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Tx(uow.tx()), &repo).await?;
    let granted = resolver
        .authorize(Db::Tx(uow.tx()), row, Wanted::SETTINGS)
        .await?;
    let row = granted.into_row();
    if row.issues_enabled == enabled {
        return Ok(enabled);
    }
    let now = uow.now();
    repo_store::set_issues_enabled(uow.tx(), row.id, enabled, now).await?;
    uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
        row.id,
        row.owner_id,
        row.name,
        None,
        vec!["issues_enabled"],
    )));
    uow.commit().await?;
    Ok(enabled)
}

/// The issue a comment belongs to, as an [`IssueRef`] of the repository `repo`, for interfaces whose paths
/// name the comment but not the issue (Gitea's `/issues/comments/{id}`). The comment must be in `repo`.
///
/// The actor must be able to read the issue: a comment of a repository the actor cannot read, or of another
/// repository, answers `NotFound`.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden` as for [`get_issue`].
pub async fn comment_issue_ref(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    comment: cove_store::ids::CommentId,
) -> Result<IssueRef, Error> {
    let issue = cove_store::issues::issue_of_comment(ctx.store().reader(), comment)
        .await?
        .ok_or(Error::NotFound)?;
    let row = cove_store::issues::get_by_id(ctx.store().reader(), issue)
        .await?
        .ok_or(Error::NotFound)?;
    let wanted = match repo {
        RepoRef::Id(id) => Some(id),
        RepoRef::Name { owner, name } => {
            cove_store::repos::get_by_name(ctx.store().reader(), &owner.to_lowercase(), &name.to_lowercase())
                .await?
                .map(|r| r.id)
        }
    };
    if wanted != Some(row.repository_id) {
        return Err(Error::NotFound);
    }
    let found = IssueRef::new(RepoRef::Id(row.repository_id), row.number);
    // The actor must be able to read the issue; otherwise its number stays hidden.
    let mut resolver = access::Resolver::new(ctx, actor);
    read_issue(ctx, &mut resolver, &found).await?;
    Ok(found)
}
