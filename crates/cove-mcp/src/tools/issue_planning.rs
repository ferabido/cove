//! The planning tools of the `issues` toolset (E10.17 to E10.19): dependencies between issues, time
//! tracking, the issue settings behind both, and bulk changes. The rules are in `cove_core::issues`
//! (`dependencies.rs`, `time_tracking.rs`, `settings.rs`, `bulk.rs`); the tools translate. Titles are
//! user content and returned as [`Untrusted`].

use cove_core::issues::{
    self, AddTime, BulkChange, Dependencies, DependencyChange, DependencyIssue, IssueRef, IssueSettings,
    Relation, Stopwatch, TimeEntry, TimeSummary, TimeTrackers, UpdateIssueSettings,
};
use cove_core::repos::RepoRef;
use cove_core::{Access, PageRequest, Scope, ScopeCategory, TimeEntryId, codes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::issues::{IssueDeleted, LabelArg, MilestoneArg, ReasonArg, StateArg};
use super::shared::{RepositoryArg, check_confirm};
use super::users::UserArg;
use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Issue)];
const WRITE_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Issue)];

macro_rules! spec {
    ($const:ident, $name:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = concat!("`", $name, "`.")]
        pub const $const: ToolSpec = ToolSpec {
            name: $name,
            title: $title,
            description: $description,
            toolset: "issues",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    GET_ISSUE_DEPENDENCIES,
    "get_issue_dependencies",
    "Get issue dependencies",
    "Show which issues block an issue (blocked_by) and which it blocks (blocks), also across repositories. Issues you may not read are only counted (hidden_*), they still keep the issue from closing.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    ADD_ISSUE_DEPENDENCY,
    "add_issue_dependency",
    "Add an issue dependency",
    "Make an issue blocked by another (blocked_by) or block another (blocks); give exactly one of them. You need write access to both issues. Circles and more than 100 links per issue are refused. While a blocker is open the issue cannot be closed, unless the repository setting is off (update_issue_settings). Returns the dependencies.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    REMOVE_ISSUE_DEPENDENCY,
    "remove_issue_dependency",
    "Remove an issue dependency",
    "Remove the link that makes an issue blocked by another (blocked_by) or block another (blocks); give exactly one of them. Removing a link that does not exist changes nothing. Returns the dependencies.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    GET_ISSUE_SETTINGS,
    "get_issue_settings",
    "Get the issue settings",
    "Show a repository's issue settings: whether issues with open blockers cannot be closed, whether time tracking is on and who may track time (writers or readers).",
    Effect::Read,
    READ_SCOPES
);
spec!(
    UPDATE_ISSUE_SETTINGS,
    "update_issue_settings",
    "Update the issue settings",
    "Change a repository's issue settings: block_close_with_open_blockers, time_tracking and time_trackers (writers or readers). Only the given fields change. Needs admin access to the repository. Returns the settings.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    GET_ISSUE_TIME,
    "get_issue_time",
    "Get the time of an issue",
    "Show the estimate, the tracked time (total and per user), whether you may track time here, whether your stopwatch runs on this issue, and the newest time entries, one page at a time.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    TRACK_TIME,
    "track_time",
    "Track time on an issue",
    "Use your stopwatch or enter time by hand on an issue: action start (one stopwatch per user; another issue's running stopwatch must be stopped first), stop (stores the elapsed time as an entry), cancel (stores nothing), add (seconds, 1 to 3,600,000) or status (your running stopwatch, if any). Needs time tracking switched on and permission to track (get_issue_settings).",
    Effect::Write { idempotent: false },
    WRITE_SCOPES
);
spec!(
    SET_ISSUE_ESTIMATE,
    "set_issue_estimate",
    "Set the estimate of an issue",
    "Set the time estimate of an issue in seconds; 0 removes it. Needs write access and time tracking switched on. Returns the time summary.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    DELETE_TIME_ENTRY,
    "delete_time_entry",
    "Delete a time entry",
    "Delete one of your own entries of tracked time (the id is in get_issue_time). Give confirm with the entry's id as text. Nothing restores it; track_time add enters it again.",
    Effect::Destructive { idempotent: false },
    WRITE_SCOPES
);
spec!(
    GET_MILESTONE_TIME,
    "get_milestone_time",
    "Get the time of a milestone",
    "Show the sum of the estimates and of the tracked time of the issues in a milestone, given by title or id.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    BULK_UPDATE_ISSUES,
    "bulk_update_issues",
    "Change several issues at once",
    "Apply the same change to up to 100 issues of one or more repositories: labels to add or remove, assignees to add or remove, a milestone (or clear_milestone), a project to add them to or remove them from (add_to_project, remove_from_project) and a state (closed with a reason, or open). Each issue is checked on its own: the result lists, per issue, whether everything applied or which part failed and why, and the other issues are changed anyway. Parts that ran before a failure stay done; repeating the call is safe.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(GET_ISSUE_DEPENDENCIES, get_issue_dependencies)
        .add(ADD_ISSUE_DEPENDENCY, add_issue_dependency)
        .add(REMOVE_ISSUE_DEPENDENCY, remove_issue_dependency)
        .add(GET_ISSUE_SETTINGS, get_issue_settings)
        .add(UPDATE_ISSUE_SETTINGS, update_issue_settings)
        .add(GET_ISSUE_TIME, get_issue_time)
        .add(TRACK_TIME, track_time)
        .add(SET_ISSUE_ESTIMATE, set_issue_estimate)
        .add(DELETE_TIME_ENTRY, delete_time_entry)
        .add(GET_MILESTONE_TIME, get_milestone_time)
        .add(BULK_UPDATE_ISSUES, bulk_update_issues);
}

fn issue_ref(repository: RepositoryArg, number: i64) -> IssueRef {
    IssueRef::new(RepoRef::from(repository), number)
}

// ---------------------------------------------------------------------------------------------------
// Dependencies

/// An issue in another issue's dependencies.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DependencyLink {
    /// The issue's id.
    pub id: i64,
    /// `owner/name` of its repository.
    pub repository: String,
    /// Its number.
    pub number: i64,
    /// `issue` or `pull_request`.
    pub item: String,
    /// The title (user content).
    pub title: Untrusted,
    /// `open` or `closed`.
    pub state: StateArg,
}

impl From<DependencyIssue> for DependencyLink {
    fn from(issue: DependencyIssue) -> DependencyLink {
        DependencyLink {
            id: issue.id.get(),
            repository: format!("{}/{}", issue.owner, issue.repository),
            number: issue.number,
            item: match issue.kind {
                issues::IssueKind::PullRequest => "pull_request",
                _ => "issue",
            }
            .to_owned(),
            title: Untrusted::bounded(&issue.title, 500),
            state: issue.state.into(),
        }
    }
}

/// The dependencies of an issue.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DependenciesView {
    /// The issues that block this one and you may read.
    pub blocked_by: Vec<DependencyLink>,
    /// The issues this one blocks and you may read.
    pub blocks: Vec<DependencyLink>,
    /// How many blockers you may not read.
    pub hidden_blocked_by: u64,
    /// How many blocked issues you may not read.
    pub hidden_blocks: u64,
    /// How many of all blockers, hidden ones included, are open.
    pub open_blockers: u64,
}

impl ToolOutput for DependenciesView {}

impl From<Dependencies> for DependenciesView {
    fn from(deps: Dependencies) -> DependenciesView {
        DependenciesView {
            blocked_by: deps.blocked_by.into_iter().map(Into::into).collect(),
            blocks: deps.blocks.into_iter().map(Into::into).collect(),
            hidden_blocked_by: deps.hidden_blocked_by,
            hidden_blocks: deps.hidden_blocks,
            open_blockers: deps.open_blockers,
        }
    }
}

/// An issue named by repository and number.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueTarget {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
}

/// Input of `get_issue_dependencies`, `get_issue_time` (plus paging) and similar.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
}

/// Input of `add_issue_dependency` and `remove_issue_dependency`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DependencyInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The issue that blocks this one; the other issue may be in another repository.
    #[serde(default)]
    pub blocked_by: Option<IssueTarget>,
    /// The issue this one blocks.
    #[serde(default)]
    pub blocks: Option<IssueTarget>,
}

fn dependency_change(input: DependencyInput) -> Result<DependencyChange, ToolError> {
    let issue = issue_ref(input.repository, input.number);
    match (input.blocked_by, input.blocks) {
        (Some(other), None) => Ok(DependencyChange {
            issue,
            relation: Relation::BlockedBy,
            other: issue_ref(other.repository, other.number),
        }),
        (None, Some(other)) => Ok(DependencyChange {
            issue,
            relation: Relation::Blocks,
            other: issue_ref(other.repository, other.number),
        }),
        (None, None) => Err(ToolError::invalid("blocked_by", codes::REQUIRED)
            .with_message("Give blocked_by or blocks: the other issue of the link.")),
        (Some(_), Some(_)) => {
            Err(ToolError::invalid("blocks", codes::INVALID)
                .with_message("Give blocked_by or blocks, not both."))
        }
    }
}

async fn get_issue_dependencies(call: ToolCall, input: IssueInput) -> Result<DependenciesView, ToolError> {
    let deps = issues::list_dependencies(
        call.ctx(),
        call.actor(),
        issue_ref(input.repository, input.number),
    )
    .await?;
    Ok(deps.into())
}

async fn add_issue_dependency(call: ToolCall, input: DependencyInput) -> Result<DependenciesView, ToolError> {
    let change = dependency_change(input)?;
    let deps = issues::add_dependency(call.ctx(), call.actor(), change)
        .await
        .map_err(|e| ToolError::from(e).rename_field("other", "blocked_by or blocks"))?;
    Ok(deps.into())
}

async fn remove_issue_dependency(
    call: ToolCall,
    input: DependencyInput,
) -> Result<DependenciesView, ToolError> {
    let change = dependency_change(input)?;
    let deps = issues::remove_dependency(call.ctx(), call.actor(), change).await?;
    Ok(deps.into())
}

// ---------------------------------------------------------------------------------------------------
// Settings

/// Who may track time.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackersArg {
    Writers,
    Readers,
}

impl From<TrackersArg> for TimeTrackers {
    fn from(who: TrackersArg) -> TimeTrackers {
        match who {
            TrackersArg::Writers => TimeTrackers::Writers,
            TrackersArg::Readers => TimeTrackers::Readers,
        }
    }
}

impl From<TimeTrackers> for TrackersArg {
    fn from(who: TimeTrackers) -> TrackersArg {
        match who {
            TimeTrackers::Writers => TrackersArg::Writers,
            TimeTrackers::Readers => TrackersArg::Readers,
        }
    }
}

/// The issue settings of a repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct SettingsView {
    /// An issue with open blockers cannot be closed.
    pub block_close_with_open_blockers: bool,
    /// Time tracking is on.
    pub time_tracking: bool,
    /// Who may track time: `writers` (users with write access) or `readers` (every signed-in user who
    /// may read the issues).
    pub time_trackers: TrackersArg,
}

impl ToolOutput for SettingsView {}

impl From<IssueSettings> for SettingsView {
    fn from(settings: IssueSettings) -> SettingsView {
        SettingsView {
            block_close_with_open_blockers: settings.block_close_with_open_blockers,
            time_tracking: settings.time_tracking,
            time_trackers: settings.time_trackers.into(),
        }
    }
}

/// Input of `get_issue_settings`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetSettingsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `update_issue_settings`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSettingsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// Block closing an issue while it has open blockers.
    #[serde(default)]
    pub block_close_with_open_blockers: Option<bool>,
    /// Switch time tracking on or off.
    #[serde(default)]
    pub time_tracking: Option<bool>,
    /// Who may track time: `writers` or `readers`.
    #[serde(default)]
    pub time_trackers: Option<TrackersArg>,
}

async fn get_issue_settings(call: ToolCall, input: GetSettingsInput) -> Result<SettingsView, ToolError> {
    let settings = issues::get_issue_settings(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(settings.into())
}

async fn update_issue_settings(
    call: ToolCall,
    input: UpdateSettingsInput,
) -> Result<SettingsView, ToolError> {
    let settings = issues::update_issue_settings(
        call.ctx(),
        call.actor(),
        UpdateIssueSettings {
            repo: input.repository.into(),
            block_close_with_open_blockers: input.block_close_with_open_blockers,
            time_tracking: input.time_tracking,
            time_trackers: input.time_trackers.map(Into::into),
        },
    )
    .await?;
    Ok(settings.into())
}

// ---------------------------------------------------------------------------------------------------
// Time

/// An entry of tracked time.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TimeEntryView {
    /// The entry's id.
    pub id: i64,
    /// Who spent it (user name); absent when the account is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The seconds.
    pub seconds: i64,
    /// When it was entered (RFC 3339, UTC).
    pub created_at: String,
}

impl From<TimeEntry> for TimeEntryView {
    fn from(entry: TimeEntry) -> TimeEntryView {
        TimeEntryView {
            id: entry.id.get(),
            user: entry.user.map(|user| user.name),
            seconds: entry.seconds,
            created_at: entry.created_at.to_string(),
        }
    }
}

/// Time spent by one user.
#[derive(Debug, Serialize, JsonSchema)]
pub struct UserSeconds {
    /// The user name; absent for accounts that are gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// The seconds.
    pub seconds: i64,
}

/// The time of an issue.
#[derive(Debug, Serialize, JsonSchema)]
pub struct IssueTimeView {
    /// Time tracking is on for the repository.
    pub enabled: bool,
    /// You may track time on this issue.
    pub can_track: bool,
    /// The estimate in seconds; 0: none.
    pub estimate_seconds: i64,
    /// All tracked time in seconds.
    pub spent_seconds: i64,
    /// The number of entries.
    pub entry_count: u64,
    /// The time per user, most first (the first 20).
    pub by_user: Vec<UserSeconds>,
    /// When your stopwatch on this issue was started (RFC 3339, UTC); absent when none runs here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_since: Option<String>,
    /// The newest entries of this page.
    pub entries: Vec<TimeEntryView>,
    /// Pass this as `cursor` to get older entries. Absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl ToolOutput for IssueTimeView {}

/// Input of `get_issue_time`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetTimeInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most entries on the page, 1 to 100; 20 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

fn summary_view(summary: TimeSummary) -> IssueTimeView {
    IssueTimeView {
        enabled: summary.enabled,
        can_track: summary.can_track,
        estimate_seconds: summary.estimate_seconds,
        spent_seconds: summary.spent_seconds,
        entry_count: summary.entries,
        by_user: summary
            .by_user
            .into_iter()
            .map(|item| UserSeconds {
                user: item.user.map(|user| user.name),
                seconds: item.seconds,
            })
            .collect(),
        running_since: summary.running_since.map(|at| at.to_string()),
        entries: Vec::new(),
        next_cursor: None,
    }
}

async fn get_issue_time(call: ToolCall, input: GetTimeInput) -> Result<IssueTimeView, ToolError> {
    let reference = issue_ref(input.repository, input.number);
    let summary = issues::get_time_summary(call.ctx(), call.actor(), reference.clone()).await?;
    let page = PageRequest {
        cursor: input.cursor.map(Into::into),
        limit: Some(input.limit.unwrap_or(20)),
    };
    let entries = issues::list_time(call.ctx(), call.actor(), reference, page).await?;
    let mut view = summary_view(summary);
    view.entries = entries.items.into_iter().map(Into::into).collect();
    view.next_cursor = entries.next_cursor.map(|cursor| cursor.as_str().to_owned());
    Ok(view)
}

/// What to do with the stopwatch or the time of an issue.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrackAction {
    Start,
    Stop,
    Cancel,
    Add,
    Status,
}

/// Input of `track_time`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackTimeInput {
    /// `start`, `stop`, `cancel`, `add` or `status`.
    pub action: TrackAction,
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`. Not needed for `status`.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// The issue's number in the repository. Not needed for `status`.
    #[serde(default)]
    pub number: Option<i64>,
    /// With `add`: the seconds, 1 to 3,600,000.
    #[serde(default)]
    pub seconds: Option<i64>,
}

/// A running stopwatch.
#[derive(Debug, Serialize, JsonSchema)]
pub struct StopwatchView {
    /// `owner/name` of the issue's repository.
    pub repository: String,
    /// The issue's number.
    pub number: i64,
    /// The issue's title (user content).
    pub title: Untrusted,
    /// When it was started (RFC 3339, UTC).
    pub started_at: String,
    /// The seconds since it was started.
    pub elapsed_seconds: i64,
}

impl From<Stopwatch> for StopwatchView {
    fn from(watch: Stopwatch) -> StopwatchView {
        StopwatchView {
            repository: format!("{}/{}", watch.owner, watch.repository),
            number: watch.number,
            title: Untrusted::bounded(&watch.title, 500),
            started_at: watch.started_at.to_string(),
            elapsed_seconds: watch.elapsed_seconds,
        }
    }
}

/// The result of `track_time`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TrackTimeResult {
    /// What happened, in a sentence.
    pub message: String,
    /// The stopwatch now running; absent when none runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopwatch: Option<StopwatchView>,
    /// The entry that `stop` or `add` stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<TimeEntryView>,
}

impl ToolOutput for TrackTimeResult {}

async fn track_time(call: ToolCall, input: TrackTimeInput) -> Result<TrackTimeResult, ToolError> {
    let target = |input: &mut TrackTimeInput| -> Result<IssueRef, ToolError> {
        match (input.repository.take(), input.number) {
            (Some(repository), Some(number)) => Ok(issue_ref(repository, number)),
            (None, _) => Err(ToolError::invalid("repository", codes::REQUIRED)),
            (_, None) => Err(ToolError::invalid("number", codes::REQUIRED)),
        }
    };
    let mut input = input;
    let none = |message: &str| TrackTimeResult {
        message: message.to_owned(),
        stopwatch: None,
        entry: None,
    };
    match input.action {
        TrackAction::Status => {
            let watch = issues::my_stopwatch(call.ctx(), call.actor()).await?;
            Ok(TrackTimeResult {
                message: if watch.is_some() {
                    "Your stopwatch runs.".to_owned()
                } else {
                    "No stopwatch runs.".to_owned()
                },
                stopwatch: watch.map(Into::into),
                entry: None,
            })
        }
        TrackAction::Start => {
            let watch = issues::start_stopwatch(call.ctx(), call.actor(), target(&mut input)?).await?;
            Ok(TrackTimeResult {
                message: "The stopwatch runs.".to_owned(),
                stopwatch: Some(watch.into()),
                entry: None,
            })
        }
        TrackAction::Stop => {
            let entry = issues::stop_stopwatch(call.ctx(), call.actor(), target(&mut input)?).await?;
            Ok(TrackTimeResult {
                message: "The stopwatch is stopped and its time stored.".to_owned(),
                stopwatch: None,
                entry: Some(entry.into()),
            })
        }
        TrackAction::Cancel => {
            issues::cancel_stopwatch(call.ctx(), call.actor(), target(&mut input)?).await?;
            Ok(none("The stopwatch is cancelled; nothing was stored."))
        }
        TrackAction::Add => {
            let seconds = input
                .seconds
                .ok_or_else(|| ToolError::invalid("seconds", codes::REQUIRED))?;
            let entry = issues::add_time(
                call.ctx(),
                call.actor(),
                AddTime {
                    issue: target(&mut input)?,
                    seconds,
                },
            )
            .await?;
            Ok(TrackTimeResult {
                message: "The time is stored.".to_owned(),
                stopwatch: None,
                entry: Some(entry.into()),
            })
        }
    }
}

/// Input of `set_issue_estimate`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EstimateInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The estimate in seconds, 0 to 360,000,000; 0 removes it.
    pub seconds: i64,
}

async fn set_issue_estimate(call: ToolCall, input: EstimateInput) -> Result<IssueTimeView, ToolError> {
    let summary = issues::set_estimate(
        call.ctx(),
        call.actor(),
        issue_ref(input.repository, input.number),
        input.seconds,
    )
    .await?;
    Ok(summary_view(summary))
}

/// Input of `delete_time_entry`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteTimeInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// The entry's id.
    pub entry: i64,
    /// The entry's id as text, to confirm which entry goes. A wrong value changes nothing.
    pub confirm: String,
}

async fn delete_time_entry(call: ToolCall, input: DeleteTimeInput) -> Result<IssueDeleted, ToolError> {
    check_confirm(&input.confirm, &input.entry.to_string())?;
    issues::delete_time(
        call.ctx(),
        call.actor(),
        issue_ref(input.repository, input.number),
        TimeEntryId::new(input.entry),
    )
    .await?;
    Ok(IssueDeleted {
        message: format!(
            "Time entry {} of issue #{} is deleted. track_time add enters time again.",
            input.entry, input.number
        ),
    })
}

/// The time of the issues in a milestone.
#[derive(Debug, Serialize, JsonSchema)]
pub struct MilestoneTimeView {
    /// Time tracking is on for the repository; when off, the sums are 0.
    pub enabled: bool,
    /// The sum of the estimates in seconds.
    pub estimate_seconds: i64,
    /// The sum of the tracked time in seconds.
    pub spent_seconds: i64,
}

impl ToolOutput for MilestoneTimeView {}

/// Input of `get_milestone_time`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MilestoneTimeInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The milestone, by title or id.
    pub milestone: MilestoneArg,
}

async fn get_milestone_time(
    call: ToolCall,
    input: MilestoneTimeInput,
) -> Result<MilestoneTimeView, ToolError> {
    let totals = issues::milestone_time(
        call.ctx(),
        call.actor(),
        input.repository.into(),
        input.milestone.into(),
    )
    .await?;
    Ok(MilestoneTimeView {
        enabled: totals.enabled,
        estimate_seconds: totals.estimate_seconds,
        spent_seconds: totals.spent_seconds,
    })
}

// ---------------------------------------------------------------------------------------------------
// Bulk

/// Input of `bulk_update_issues`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkInput {
    /// The issues, 1 to 100, each with its repository.
    pub issues: Vec<IssueTarget>,
    /// Labels to put on every issue, by name or id.
    #[serde(default)]
    pub add_labels: Vec<LabelArg>,
    /// Labels to take off every issue.
    #[serde(default)]
    pub remove_labels: Vec<LabelArg>,
    /// Users to assign, by name or id; each needs write access to the issue's repository.
    #[serde(default)]
    pub add_assignees: Vec<UserArg>,
    /// Users to take off.
    #[serde(default)]
    pub remove_assignees: Vec<UserArg>,
    /// Put every issue into this milestone, by title or id (of its own repository).
    #[serde(default)]
    pub milestone: Option<MilestoneArg>,
    /// Take every issue out of its milestone (ignored when milestone is given).
    #[serde(default)]
    pub clear_milestone: bool,
    /// Put every issue on this project's board (its id), in the default column; each issue must be one
    /// the project can hold.
    #[serde(default)]
    pub add_to_project: Option<i64>,
    /// Take every issue off this project's board (its id).
    #[serde(default)]
    pub remove_from_project: Option<i64>,
    /// `closed` closes the issues, `open` reopens them.
    #[serde(default)]
    pub state: Option<StateArg>,
    /// Why they are closed: `completed` (default), `not_planned` or `duplicate`. Only with state `closed`.
    #[serde(default)]
    pub state_reason: Option<ReasonArg>,
}

/// What happened to one issue of a bulk change.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BulkItem {
    /// The repository as given: its id, or `owner/name`.
    pub repository: String,
    /// The issue's number.
    pub number: i64,
    /// Everything applied.
    pub ok: bool,
    /// When not ok: the part that failed (`remove_labels`, `add_labels`, `remove_assignees`,
    /// `add_assignees`, `milestone`, `remove_from_project`, `add_to_project` or `state`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_part: Option<String>,
    /// When not ok: the error code (`not_found`, `forbidden`, `conflict`, `invalid`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// When not ok: the conflict's code or what to fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The result of `bulk_update_issues`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct BulkView {
    /// How many issues were changed completely.
    pub applied: usize,
    /// How many issues failed in some part.
    pub failed: usize,
    /// One entry per issue, in the order given.
    pub results: Vec<BulkItem>,
}

impl ToolOutput for BulkView {}

async fn bulk_update_issues(call: ToolCall, input: BulkInput) -> Result<BulkView, ToolError> {
    if input.state_reason.is_some() && !matches!(input.state, Some(StateArg::Closed)) {
        return Err(ToolError::invalid("state_reason", codes::INVALID)
            .with_message("state_reason goes with state closed only."));
    }
    let change = BulkChange {
        issues: input
            .issues
            .into_iter()
            .map(|target| issue_ref(target.repository, target.number))
            .collect(),
        add_labels: input.add_labels.into_iter().map(Into::into).collect(),
        remove_labels: input.remove_labels.into_iter().map(Into::into).collect(),
        add_assignees: input.add_assignees.into_iter().map(Into::into).collect(),
        remove_assignees: input.remove_assignees.into_iter().map(Into::into).collect(),
        milestone: input.milestone.map(Into::into),
        clear_milestone: input.clear_milestone,
        add_to_project: input.add_to_project.map(cove_core::ProjectId::new),
        remove_from_project: input.remove_from_project.map(cove_core::ProjectId::new),
        state: input.state.map(Into::into),
        state_reason: input.state_reason.map(Into::into),
    };
    let result = issues::bulk_update_issues(call.ctx(), call.actor(), change)
        .await
        .map_err(|e| ToolError::from(e).rename_field("changes", "issues"))?;
    let (applied, failed) = (result.applied(), result.failed());
    let results = result
        .outcomes
        .into_iter()
        .map(|outcome| {
            let repository = match &outcome.issue.repo {
                RepoRef::Id(id) => id.get().to_string(),
                RepoRef::Name { owner, name } => format!("{owner}/{name}"),
            };
            let (failed_part, error, message) = match outcome.failure {
                None => (None, None, None),
                Some(failure) => {
                    let tool_error = ToolError::from(failure.error);
                    let detail = tool_error
                        .conflict()
                        .map(str::to_owned)
                        .or_else(|| {
                            let fields: Vec<String> = tool_error
                                .fields()
                                .iter()
                                .map(|field| format!("{}: {}", field.field, field.code))
                                .collect();
                            (!fields.is_empty()).then(|| fields.join(", "))
                        })
                        .unwrap_or_else(|| tool_error.message().to_owned());
                    (
                        Some(failure.step.to_owned()),
                        Some(tool_error.code().to_owned()),
                        Some(detail),
                    )
                }
            };
            BulkItem {
                repository,
                number: outcome.issue.number,
                ok: failed_part.is_none(),
                failed_part,
                error,
                message,
            }
        })
        .collect();
    Ok(BulkView {
        applied,
        failed,
        results,
    })
}
