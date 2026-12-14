//! More tools of the `issues` toolset: reactions (E10.15), pins, locks and due dates (E10.16) and
//! organization labels (E10.21). The rules are in `cove_core::issues`; the tools translate.
//!
//! User-written texts are `Untrusted`; user names and label names are plain strings, as in
//! [`super::issues`].

use cove_core::issues::{self, Reaction, ReactionGroup, ReactionTarget};
use cove_core::repos::RepoRef;
use cove_core::{Access, CommentId, Scope, ScopeCategory};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::call::ToolCall;
use crate::error::ToolError;
use crate::output::ToolOutput;
use crate::registry::{Budget, Effect, Registry, ToolSpec};
use crate::tools::shared::RepositoryArg;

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
    LIST_REACTIONS,
    "list_reactions",
    "List reactions",
    "List the reactions on an issue (or on one of its comments, with comment): for each reaction how many users chose it, whether you did, and the first users.",
    Effect::Read,
    READ_SCOPES
);
spec!(
    ADD_REACTION,
    "add_reaction",
    "React",
    "React to an issue (or to one of its comments, with comment) with one of +1, -1, laugh, hooray, confused, heart, rocket, eyes. Reacting twice changes nothing. While the conversation is locked only collaborators may react. Returns the reactions of the target.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);
spec!(
    REMOVE_REACTION,
    "remove_reaction",
    "Take a reaction back",
    "Take back your own reaction on an issue (or on one of its comments, with comment). A reaction you did not give changes nothing. Returns the reactions of the target.",
    Effect::Write { idempotent: true },
    WRITE_SCOPES
);

/// Adds the tools.
pub fn register(registry: &mut Registry) {
    registry
        .add(LIST_REACTIONS, list_reactions)
        .add(ADD_REACTION, add_reaction)
        .add(REMOVE_REACTION, remove_reaction);
}

// ---------------------------------------------------------------------------------------------------
// Reactions

/// A reaction of Gitea's set.
// No doc comments on the variants: the schema stays a plain `enum`.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
pub enum ReactionArg {
    #[serde(rename = "+1")]
    Plus,
    #[serde(rename = "-1")]
    Minus,
    #[serde(rename = "laugh")]
    Laugh,
    #[serde(rename = "hooray")]
    Hooray,
    #[serde(rename = "confused")]
    Confused,
    #[serde(rename = "heart")]
    Heart,
    #[serde(rename = "rocket")]
    Rocket,
    #[serde(rename = "eyes")]
    Eyes,
}

impl From<ReactionArg> for Reaction {
    fn from(reaction: ReactionArg) -> Reaction {
        match reaction {
            ReactionArg::Plus => Reaction::Plus,
            ReactionArg::Minus => Reaction::Minus,
            ReactionArg::Laugh => Reaction::Laugh,
            ReactionArg::Hooray => Reaction::Hooray,
            ReactionArg::Confused => Reaction::Confused,
            ReactionArg::Heart => Reaction::Heart,
            ReactionArg::Rocket => Reaction::Rocket,
            ReactionArg::Eyes => Reaction::Eyes,
        }
    }
}

impl From<Reaction> for ReactionArg {
    fn from(reaction: Reaction) -> ReactionArg {
        match reaction {
            Reaction::Plus => ReactionArg::Plus,
            Reaction::Minus => ReactionArg::Minus,
            Reaction::Laugh => ReactionArg::Laugh,
            Reaction::Hooray => ReactionArg::Hooray,
            Reaction::Confused => ReactionArg::Confused,
            Reaction::Heart => ReactionArg::Heart,
            Reaction::Rocket => ReactionArg::Rocket,
            Reaction::Eyes => ReactionArg::Eyes,
        }
    }
}

/// One reaction on a target.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReactionView {
    /// The reaction.
    pub reaction: ReactionArg,
    /// How many users chose it.
    pub count: u64,
    /// Whether you did.
    pub reacted: bool,
    /// The user names of the first users (at most 20).
    pub users: Vec<String>,
}

impl From<ReactionGroup> for ReactionView {
    fn from(group: ReactionGroup) -> ReactionView {
        ReactionView {
            reaction: group.reaction.into(),
            count: group.count,
            reacted: group.reacted,
            users: group.users.into_iter().map(|user| user.name).collect(),
        }
    }
}

/// The reactions of an issue or a comment.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ReactionsView {
    /// The issue's number.
    pub issue_number: i64,
    /// The comment's id; absent: the issue itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<i64>,
    /// The reactions in the order +1, -1, laugh, hooray, confused, heart, rocket, eyes; reactions nobody chose are left out.
    pub reactions: Vec<ReactionView>,
}

impl ToolOutput for ReactionsView {}

/// Input of `list_reactions`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListReactionsInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// A comment's id; omit for the issue itself.
    #[serde(default)]
    pub comment: Option<i64>,
}

/// Input of `add_reaction` and `remove_reaction`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReactionInput {
    /// The repository: its numeric id, or `{"owner": ..., "name": ...}`.
    pub repository: RepositoryArg,
    /// The issue's number in the repository.
    pub number: i64,
    /// A comment's id; omit for the issue itself.
    #[serde(default)]
    pub comment: Option<i64>,
    /// `+1`, `-1`, `laugh`, `hooray`, `confused`, `heart`, `rocket` or `eyes`.
    pub reaction: ReactionArg,
}

fn target(repository: RepositoryArg, number: i64, comment: Option<i64>) -> ReactionTarget {
    ReactionTarget {
        issue: issues::IssueRef::new(RepoRef::from(repository), number),
        comment: comment.map(CommentId::new),
    }
}

fn view(number: i64, comment: Option<i64>, groups: Vec<ReactionGroup>) -> ReactionsView {
    ReactionsView {
        issue_number: number,
        comment,
        reactions: groups.into_iter().map(ReactionView::from).collect(),
    }
}

async fn list_reactions(call: ToolCall, input: ListReactionsInput) -> Result<ReactionsView, ToolError> {
    let (number, comment) = (input.number, input.comment);
    let groups = issues::list_reactions(
        call.ctx(),
        call.actor(),
        target(input.repository, number, comment),
    )
    .await?;
    Ok(view(number, comment, groups))
}

async fn add_reaction(call: ToolCall, input: ReactionInput) -> Result<ReactionsView, ToolError> {
    let (number, comment) = (input.number, input.comment);
    let groups = issues::add_reaction(
        call.ctx(),
        call.actor(),
        target(input.repository, number, comment),
        input.reaction.into(),
    )
    .await?;
    Ok(view(number, comment, groups))
}

async fn remove_reaction(call: ToolCall, input: ReactionInput) -> Result<ReactionsView, ToolError> {
    let (number, comment) = (input.number, input.comment);
    let groups = issues::remove_reaction(
        call.ctx(),
        call.actor(),
        target(input.repository, number, comment),
        input.reaction.into(),
    )
    .await?;
    Ok(view(number, comment, groups))
}
