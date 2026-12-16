//! The `social` toolset, activity part (E17.5, E17.6): `list_activity`, `get_repository_activity`,
//! `set_activity_privacy`, `get_contribution_heatmap` and `get_profile_readme`, over `cove_core::activity`. The rules (who sees which actions, private
//! activity, units that are switched off) are in the service; the tools translate.

use cove_core::activity::{
    self, Activity, ActivityFilter, ActivityKind, ActivitySummary, HeatmapDay, Period, ProfileReadme,
};
use cove_core::orgs::OrgRef;
use cove_core::users::UserRef;
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;
use crate::tools::users::UserArg;

const READ_SCOPES: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_USER_SCOPES: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::User)];

/// `list_activity`.
pub const LIST_ACTIVITY: ToolSpec = ToolSpec {
    name: "list_activity",
    title: "List activity",
    description: "List what people did (pushes, issues, pull requests, releases, stars), newest first, one page at a time. Name a user, an organization or a repository; with none of them you get your own dashboard (your actions, what happened in your repositories and in those you watch). Shows only what you may see: private repositories and people who keep their activity private stay hidden.",
    toolset: "social",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_repository_activity`.
pub const GET_REPOSITORY_ACTIVITY: ToolSpec = ToolSpec {
    name: "get_repository_activity",
    title: "Get repository activity",
    description: "Summarize what happened in a repository you may read over a period: issues opened and closed, pull requests opened, merged and closed, pushes, and the most active users.",
    toolset: "social",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `set_activity_privacy`.
pub const SET_ACTIVITY_PRIVACY: ToolSpec = ToolSpec {
    name: "set_activity_privacy",
    title: "Set activity privacy",
    description: "Keep your activity private (only you and administrators see your actions in feeds, the heatmap and repository activity) or make it public again. Returns the new state.",
    toolset: "social",
    effect: Effect::Write { idempotent: true },
    open_world: false,
    scopes: WRITE_USER_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_contribution_heatmap`.
pub const GET_CONTRIBUTION_HEATMAP: ToolSpec = ToolSpec {
    name: "get_contribution_heatmap",
    title: "Get contribution heatmap",
    description: "How many actions a user did on each day of the last year, oldest day first; days without actions are left out. Counts only what you may see (private repositories and private activity are not counted).",
    toolset: "social",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// `get_profile_readme`.
pub const GET_PROFILE_README: ToolSpec = ToolSpec {
    name: "get_profile_readme",
    title: "Get profile README",
    description: "The README a user shows on their profile: the README of their `.profile` repository, when you may read it. Absent when there is none.",
    toolset: "social",
    effect: Effect::Read,
    open_world: false,
    scopes: READ_SCOPES,
    budget: Budget::DEFAULT,
};

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(GET_CONTRIBUTION_HEATMAP, get_contribution_heatmap)
        .add(GET_PROFILE_README, get_profile_readme);
    registry
        .add(LIST_ACTIVITY, list_activity)
        .add(GET_REPOSITORY_ACTIVITY, get_repository_activity)
        .add(SET_ACTIVITY_PRIVACY, set_activity_privacy);
}

/// Input of `list_activity`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListActivityInput {
    /// Only what this user did: the name or the numeric id.
    #[serde(default)]
    pub user: Option<UserArg>,
    /// Only what happened in the repositories of this organization (its name).
    #[serde(default)]
    pub organization: Option<String>,
    /// Only what happened in this repository.
    #[serde(default)]
    pub repository: Option<RepositoryArg>,
    /// Only these kinds, for example `push`, `issue_opened`, `pull_merged`; omit for all.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most actions on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// An action.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ActivityView {
    /// Its position in the stream.
    pub id: i64,
    /// What happened: `push`, `issue_opened`, `pull_merged`, `release_published`, ...
    pub kind: String,
    /// The repository as `owner/name`.
    pub repository: String,
    /// Who did it.
    pub user: String,
    /// The number of the issue or pull request, when the action is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    /// The title of the issue or pull request (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<Untrusted>,
    /// The reference of a push, a branch or a tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ref_name: Option<String>,
    /// When (RFC 3339, UTC).
    pub at: String,
}

impl ToolOutput for ActivityView {}

impl From<Activity> for ActivityView {
    fn from(item: Activity) -> ActivityView {
        ActivityView {
            id: item.id,
            kind: item.kind.as_str().to_owned(),
            repository: format!("{}/{}", item.repository.owner, item.repository.name),
            user: item.actor.name,
            number: item.thread.as_ref().map(|t| t.number),
            title: item.thread.as_ref().and_then(|t| Untrusted::non_empty(&t.title)),
            ref_name: item.ref_name,
            at: item.at.to_string(),
        }
    }
}

async fn list_activity(call: ToolCall, input: ListActivityInput) -> Result<Listing<ActivityView>, ToolError> {
    let named = u8::from(input.user.is_some())
        + u8::from(input.organization.is_some())
        + u8::from(input.repository.is_some());
    if named > 1 {
        return Err(ToolError::invalid("user", "conflict"));
    }
    let kinds = input
        .kinds
        .iter()
        .map(|kind| ActivityKind::parse(kind).ok_or_else(|| ToolError::invalid("kinds", "invalid")))
        .collect::<Result<Vec<_>, _>>()?;
    let filter = ActivityFilter {
        kinds,
        ..ActivityFilter::default()
    };
    let user: Option<UserRef> = input.user.map(Into::into);
    let organization = input.organization.map(OrgRef::Name);
    let repository: Option<cove_core::repos::RepoRef> = input.repository.map(Into::into);
    call.page(
        input.cursor,
        input.limit,
        |page| {
            let (ctx, actor, filter) = (call.ctx(), call.actor(), filter.clone());
            let (user, organization, repository) = (user.clone(), organization.clone(), repository.clone());
            async move {
                match (user, organization, repository) {
                    (Some(user), _, _) => activity::list_user_activity(ctx, actor, user, filter, page).await,
                    (_, Some(org), _) => {
                        activity::list_organization_activity(ctx, actor, org, filter, page).await
                    }
                    (_, _, Some(repo)) => {
                        activity::list_repository_activity(ctx, actor, repo, filter, page).await
                    }
                    _ => activity::list_dashboard_activity(ctx, actor, filter, page).await,
                }
            }
        },
        ActivityView::from,
    )
    .await
}

/// Input of `get_repository_activity`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryActivityInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// `day`, `week`, `month`, `quarter`, `half_year` or `year`; `week` when omitted.
    #[serde(default)]
    pub period: Option<String>,
}

/// A user and how active they were.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ActiveUserView {
    /// The user's name.
    pub user: String,
    /// Their actions in the period.
    pub actions: u64,
}

/// What happened in a repository in a period.
#[derive(Debug, Serialize, JsonSchema)]
pub struct RepositoryActivityView {
    /// The period asked for.
    pub period: String,
    /// The start of the period (RFC 3339, UTC).
    pub since: String,
    /// Issues opened.
    pub issues_opened: u64,
    /// Issues closed.
    pub issues_closed: u64,
    /// Pull requests opened.
    pub pulls_opened: u64,
    /// Pull requests merged.
    pub pulls_merged: u64,
    /// Pull requests closed without being merged.
    pub pulls_closed: u64,
    /// Pushes and new branches and tags.
    pub pushes: u64,
    /// All recorded actions.
    pub total: u64,
    /// The most active users, most active first.
    pub active_users: Vec<ActiveUserView>,
}

impl ToolOutput for RepositoryActivityView {}

impl From<ActivitySummary> for RepositoryActivityView {
    fn from(s: ActivitySummary) -> RepositoryActivityView {
        RepositoryActivityView {
            period: s.period.as_str().to_owned(),
            since: s.since.to_string(),
            issues_opened: s.issues_opened,
            issues_closed: s.issues_closed,
            pulls_opened: s.pulls_opened,
            pulls_merged: s.pulls_merged,
            pulls_closed: s.pulls_closed,
            pushes: s.pushes,
            total: s.total,
            active_users: s
                .active_users
                .into_iter()
                .map(|u| ActiveUserView {
                    user: u.user.name,
                    actions: u.actions,
                })
                .collect(),
        }
    }
}

async fn get_repository_activity(
    call: ToolCall,
    input: RepositoryActivityInput,
) -> Result<RepositoryActivityView, ToolError> {
    let period = match input.period.as_deref() {
        None => Period::Week,
        Some(text) => Period::parse(text).ok_or_else(|| ToolError::invalid("period", "invalid"))?,
    };
    let summary =
        activity::repository_activity_summary(call.ctx(), call.actor(), input.repository.into(), period)
            .await?;
    Ok(summary.into())
}

/// Input of `set_activity_privacy`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActivityPrivacyInput {
    /// Keep your activity private (true) or public (false).
    pub private: bool,
}

/// The state after `set_activity_privacy`.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ActivityPrivacyResult {
    /// Your activity is private now.
    pub private: bool,
}

impl ToolOutput for ActivityPrivacyResult {}

async fn set_activity_privacy(
    call: ToolCall,
    input: ActivityPrivacyInput,
) -> Result<ActivityPrivacyResult, ToolError> {
    let me = call
        .actor()
        .user_id()
        .ok_or_else(|| ToolError::from(cove_core::Error::Unauthenticated))?;
    let private =
        activity::set_activity_private(call.ctx(), call.actor(), UserRef::Id(me), input.private).await?;
    Ok(ActivityPrivacyResult { private })
}

/// Input of `get_contribution_heatmap` and `get_profile_readme`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserOnlyInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
}

/// A day with actions.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HeatmapDayView {
    /// The day (`YYYY-MM-DD`, UTC).
    pub day: String,
    /// The start of the day in Unix seconds.
    pub timestamp: i64,
    /// How many actions.
    pub contributions: u64,
}

/// The heatmap of a user.
#[derive(Debug, Serialize, JsonSchema)]
pub struct HeatmapView {
    /// The days with actions, oldest first.
    pub days: Vec<HeatmapDayView>,
    /// The sum of the contributions.
    pub total: u64,
}

impl ToolOutput for HeatmapView {}

fn day_name(timestamp: i64) -> String {
    cove_core::Timestamp::from_unix_millis(timestamp * 1000)
        .to_string()
        .chars()
        .take(10)
        .collect()
}

impl From<Vec<HeatmapDay>> for HeatmapView {
    fn from(days: Vec<HeatmapDay>) -> HeatmapView {
        HeatmapView {
            total: days.iter().map(|d| d.contributions).sum(),
            days: days
                .into_iter()
                .map(|d| HeatmapDayView {
                    day: day_name(d.timestamp),
                    timestamp: d.timestamp,
                    contributions: d.contributions,
                })
                .collect(),
        }
    }
}

async fn get_contribution_heatmap(call: ToolCall, input: UserOnlyInput) -> Result<HeatmapView, ToolError> {
    let days = activity::contribution_heatmap(call.ctx(), call.actor(), input.user.into()).await?;
    Ok(days.into())
}

/// The README of a profile.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProfileReadmeView {
    /// Whether the user has a profile README you may read.
    pub found: bool,
    /// The repository it comes from, as `owner/name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// The file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The Markdown source (user content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<Untrusted>,
    /// The file is longer than the text shown.
    pub truncated: bool,
}

impl ToolOutput for ProfileReadmeView {}

impl From<Option<ProfileReadme>> for ProfileReadmeView {
    fn from(readme: Option<ProfileReadme>) -> ProfileReadmeView {
        match readme {
            Some(r) => ProfileReadmeView {
                found: true,
                repository: Some(r.repository),
                path: Some(r.path),
                text: Some(Untrusted::new(r.text)),
                truncated: r.truncated,
            },
            None => ProfileReadmeView {
                found: false,
                repository: None,
                path: None,
                text: None,
                truncated: false,
            },
        }
    }
}

async fn get_profile_readme(call: ToolCall, input: UserOnlyInput) -> Result<ProfileReadmeView, ToolError> {
    let readme = activity::get_profile_readme(call.ctx(), call.actor(), input.user.into()).await?;
    Ok(readme.into())
}
