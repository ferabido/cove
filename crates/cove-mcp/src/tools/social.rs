//! The `social` toolset, following and topics (E17.7): `follow_user`, `unfollow_user`, `get_follow_state`,
//! `list_followers`, `list_following`, `list_repository_topics`, `set_repository_topics` and
//! `search_topics`, over `cove_core::follows` and `cove_core::topics`. The rules are in the services.

use cove_core::follows::{self, FollowState, Person};
use cove_core::insights::{self, Insights, InsightsState};
use cove_core::topics::{self, Topic};
use cove_core::{Access, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::{Listing, ToolOutput, Untrusted};
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;
use crate::tools::users::UserArg;

const READ_REPOSITORY: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::Repository)];
const WRITE_USER: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::User)];
const WRITE_REPOSITORY: &[Scope] = &[Scope::Category(Access::Write, ScopeCategory::Repository)];
const READ_USER: &[Scope] = &[Scope::Category(Access::Read, ScopeCategory::User)];

macro_rules! spec {
    ($name:ident, $tool:literal, $title:literal, $description:literal, $effect:expr, $scopes:expr) => {
        #[doc = $title]
        pub const $name: ToolSpec = ToolSpec {
            name: $tool,
            title: $title,
            description: $description,
            toolset: "social",
            effect: $effect,
            open_world: false,
            scopes: $scopes,
            budget: Budget::DEFAULT,
        };
    };
}

spec!(
    FOLLOW_USER,
    "follow_user",
    "Follow a user",
    "Follow a user, as the signed-in user. Following twice changes nothing; you cannot follow yourself. What they do then shows in your activity dashboard. Returns the counts.",
    Effect::Write { idempotent: true },
    WRITE_USER
);
spec!(
    UNFOLLOW_USER,
    "unfollow_user",
    "Unfollow a user",
    "Stop following a user. Unfollowing somebody you do not follow changes nothing. Returns the counts.",
    Effect::Write { idempotent: true },
    WRITE_USER
);
spec!(
    GET_FOLLOW_STATE,
    "get_follow_state",
    "Get follow state",
    "How many users follow a user, how many they follow, and whether you follow them.",
    Effect::Read,
    READ_USER
);
spec!(
    LIST_FOLLOWERS,
    "list_followers",
    "List followers",
    "List the users who follow a user, newest follow first, one page at a time.",
    Effect::Read,
    READ_USER
);
spec!(
    LIST_FOLLOWING,
    "list_following",
    "List followed users",
    "List the users a user follows, newest follow first, one page at a time.",
    Effect::Read,
    READ_USER
);
spec!(
    LIST_REPOSITORY_TOPICS,
    "list_repository_topics",
    "List repository topics",
    "List the topics of a repository you may read.",
    Effect::Read,
    READ_REPOSITORY
);
spec!(
    SET_REPOSITORY_TOPICS,
    "set_repository_topics",
    "Set repository topics",
    "Replace the topics of a repository you administer. A topic is lowercase letters, digits and '-', at most 35 characters; at most 25 per repository. Returns the new list.",
    Effect::Write { idempotent: true },
    WRITE_REPOSITORY
);
spec!(
    GET_REPOSITORY_INSIGHTS,
    "get_repository_insights",
    "Get repository insights",
    "Statistics of the default branch of a repository you may read: contributors with their commits and lines, commits and lines per week, and the newest commits with their graph lanes. Computed by a background job and cached: state 'pending' means nothing is ready yet (ask again shortly), 'stale' means the numbers are for an older tip and are being refreshed.",
    Effect::Read,
    READ_REPOSITORY
);
spec!(
    SEARCH_TOPICS,
    "search_topics",
    "Search topics",
    "List the topics used by repositories you may see, by name, with how many such repositories each has; optionally only those containing a text. Use search_repositories with a topic to list its repositories.",
    Effect::Read,
    READ_REPOSITORY
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(FOLLOW_USER, follow_user)
        .add(UNFOLLOW_USER, unfollow_user)
        .add(GET_FOLLOW_STATE, get_follow_state)
        .add(LIST_FOLLOWERS, list_followers)
        .add(LIST_FOLLOWING, list_following)
        .add(LIST_REPOSITORY_TOPICS, list_repository_topics)
        .add(SET_REPOSITORY_TOPICS, set_repository_topics)
        .add(GET_REPOSITORY_INSIGHTS, get_repository_insights)
        .add(SEARCH_TOPICS, search_topics);
}

/// Input of the follow tools.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UserInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
}

/// Input of the follow lists.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListPeopleInput {
    /// The user: the name (case does not matter) or the numeric id.
    pub user: UserArg,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most users on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// The follows of a user.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FollowResult {
    /// The user's id.
    pub user_id: i64,
    /// How many users follow them.
    pub followers: u64,
    /// How many users they follow.
    pub following: u64,
    /// You follow them.
    pub followed_by_you: bool,
}

impl ToolOutput for FollowResult {}

impl From<FollowState> for FollowResult {
    fn from(state: FollowState) -> FollowResult {
        FollowResult {
            user_id: state.user.get(),
            followers: state.followers,
            following: state.following,
            followed_by_you: state.followed_by_actor,
        }
    }
}

/// A person in a follow list.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PersonView {
    /// The user's id.
    pub user_id: i64,
    /// The user's name.
    pub user: String,
    /// The display name (user content); absent when none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<Untrusted>,
    /// Since when (RFC 3339, UTC).
    pub since: String,
}

impl ToolOutput for PersonView {}

impl From<Person> for PersonView {
    fn from(person: Person) -> PersonView {
        PersonView {
            user_id: person.id.get(),
            display_name: Untrusted::non_empty(&person.display_name),
            user: person.name,
            since: person.since.to_string(),
        }
    }
}

async fn follow_user(call: ToolCall, input: UserInput) -> Result<FollowResult, ToolError> {
    Ok(follows::follow_user(call.ctx(), call.actor(), input.user.into())
        .await?
        .into())
}

async fn unfollow_user(call: ToolCall, input: UserInput) -> Result<FollowResult, ToolError> {
    Ok(
        follows::unfollow_user(call.ctx(), call.actor(), input.user.into())
            .await?
            .into(),
    )
}

async fn get_follow_state(call: ToolCall, input: UserInput) -> Result<FollowResult, ToolError> {
    Ok(
        follows::get_follow_state(call.ctx(), call.actor(), input.user.into())
            .await?
            .into(),
    )
}

async fn list_followers(call: ToolCall, input: ListPeopleInput) -> Result<Listing<PersonView>, ToolError> {
    let user: cove_core::users::UserRef = input.user.into();
    call.page(
        input.cursor,
        input.limit,
        |page| follows::list_followers(call.ctx(), call.actor(), user.clone(), page),
        PersonView::from,
    )
    .await
}

async fn list_following(call: ToolCall, input: ListPeopleInput) -> Result<Listing<PersonView>, ToolError> {
    let user: cove_core::users::UserRef = input.user.into();
    call.page(
        input.cursor,
        input.limit,
        |page| follows::list_following(call.ctx(), call.actor(), user.clone(), page),
        PersonView::from,
    )
    .await
}

/// Input of `list_repository_topics`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
}

/// Input of `set_repository_topics`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetTopicsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// All topics the repository should have; an empty list removes them.
    pub topics: Vec<String>,
}

/// The topics of a repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TopicsResult {
    /// The topics, by name.
    pub topics: Vec<String>,
}

impl ToolOutput for TopicsResult {}

async fn list_repository_topics(call: ToolCall, input: RepositoryInput) -> Result<TopicsResult, ToolError> {
    let topics = topics::list_repository_topics(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(TopicsResult { topics })
}

async fn set_repository_topics(call: ToolCall, input: SetTopicsInput) -> Result<TopicsResult, ToolError> {
    let topics =
        topics::set_repository_topics(call.ctx(), call.actor(), input.repository.into(), input.topics)
            .await?;
    Ok(TopicsResult { topics })
}

/// Input of `search_topics`.
#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchTopicsInput {
    /// Only topics containing this text; omit for all.
    #[serde(default)]
    pub text: Option<String>,
    /// The next_cursor of the previous page; omit for the first page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The most topics on the page, 1 to 100; 50 when omitted.
    #[serde(default)]
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// A topic with its use.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TopicView {
    /// The topic.
    pub topic: String,
    /// How many repositories you may see with it.
    pub repositories: u64,
}

impl ToolOutput for TopicView {}

impl From<Topic> for TopicView {
    fn from(topic: Topic) -> TopicView {
        TopicView {
            topic: topic.name,
            repositories: topic.repositories,
        }
    }
}

async fn search_topics(call: ToolCall, input: SearchTopicsInput) -> Result<Listing<TopicView>, ToolError> {
    let text = input.text;
    call.page(
        input.cursor,
        input.limit,
        |page| topics::search_topics(call.ctx(), call.actor(), text.as_deref(), page),
        TopicView::from,
    )
    .await
}

/// A contributor.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ContributorView {
    /// The name (user content).
    pub name: Untrusted,
    /// The e-mail address.
    pub email: String,
    /// Commits.
    pub commits: u64,
    /// Lines added over the commits whose diff was counted.
    pub insertions: u64,
    /// Lines removed over the commits whose diff was counted.
    pub deletions: u64,
    /// The first commit (RFC 3339, UTC).
    pub first: String,
    /// The latest commit (RFC 3339, UTC).
    pub last: String,
}

/// One week.
#[derive(Debug, Serialize, JsonSchema)]
pub struct WeekView {
    /// Monday of the week (RFC 3339, UTC).
    pub start: String,
    /// Commits.
    pub commits: u64,
    /// Lines added.
    pub insertions: u64,
    /// Lines removed.
    pub deletions: u64,
}

/// A commit of the graph.
#[derive(Debug, Serialize, JsonSchema)]
pub struct GraphCommitView {
    /// The commit id.
    pub id: String,
    /// The first line of the message (user content).
    pub summary: Untrusted,
    /// The author's name (user content).
    pub author: Untrusted,
    /// The parents.
    pub parents: Vec<String>,
    /// The column of the commit in the graph.
    pub lane: usize,
    /// The columns the parents are reached in.
    pub parent_lanes: Vec<usize>,
}

/// The insights of a repository.
#[derive(Debug, Serialize, JsonSchema)]
pub struct InsightsResult {
    /// `current`, `stale`, `pending` or `empty`.
    pub state: String,
    /// The tip the numbers are for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Commits counted.
    pub commits: u64,
    /// The history was longer than the bound; older commits are not counted.
    pub truncated: bool,
    /// Commits whose diff was counted for the line numbers.
    pub diff_commits: u64,
    /// The busiest contributors.
    pub contributors: Vec<ContributorView>,
    /// The weeks, oldest first.
    pub weeks: Vec<WeekView>,
    /// The newest commits with their lanes.
    pub graph: Vec<GraphCommitView>,
}

impl ToolOutput for InsightsResult {}

fn rfc3339(seconds: i64) -> String {
    cove_core::Timestamp::from_unix_millis(seconds.saturating_mul(1000)).to_string()
}

fn state_name(state: InsightsState) -> &'static str {
    match state {
        InsightsState::Current => "current",
        InsightsState::Stale => "stale",
        InsightsState::Pending => "pending",
        InsightsState::Empty => "empty",
    }
}

fn insights_result(state: InsightsState, data: Option<Insights>) -> InsightsResult {
    let state = state_name(state).to_owned();
    let Some(data) = data else {
        return InsightsResult {
            state,
            commit: None,
            commits: 0,
            truncated: false,
            diff_commits: 0,
            contributors: Vec::new(),
            weeks: Vec::new(),
            graph: Vec::new(),
        };
    };
    InsightsResult {
        state,
        commit: Some(data.commit),
        commits: data.commits,
        truncated: data.truncated,
        diff_commits: data.diff_commits,
        contributors: data
            .contributors
            .into_iter()
            .map(|c| ContributorView {
                name: Untrusted::new(c.name),
                email: c.email,
                commits: c.commits,
                insertions: c.insertions,
                deletions: c.deletions,
                first: rfc3339(c.first),
                last: rfc3339(c.last),
            })
            .collect(),
        weeks: data
            .weeks
            .into_iter()
            .map(|w| WeekView {
                start: rfc3339(w.start),
                commits: w.commits,
                insertions: w.insertions,
                deletions: w.deletions,
            })
            .collect(),
        graph: data
            .graph
            .into_iter()
            .map(|g| GraphCommitView {
                id: g.id,
                summary: Untrusted::new(g.summary),
                author: Untrusted::new(g.author),
                parents: g.parents,
                lane: g.lane,
                parent_lanes: g.parent_lanes,
            })
            .collect(),
    }
}

async fn get_repository_insights(
    call: ToolCall,
    input: RepositoryInput,
) -> Result<InsightsResult, ToolError> {
    let view = insights::get_repository_insights(call.ctx(), call.actor(), input.repository.into()).await?;
    Ok(insights_result(view.state, view.insights))
}
