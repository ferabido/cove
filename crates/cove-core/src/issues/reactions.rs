//! Reactions (E10.15): the emoji reactions of Gitea's set on issues and on comments.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`add_reaction`], [`remove_reaction`] | react, take the reaction back | everyone signed in who may read the issue; while the conversation is locked only its collaborators (`policy::take_part`) |
//! | [`list_reactions`] | the reactions of one target, grouped | whoever may read the issue |
//! | [`list_conversation_reactions`] | the reactions of the issue and of some comments in one go (the page) | whoever may read the issue |
//!
//! The set is [`Reaction`]: `+1`, `-1`, `laugh`, `hooray`, `confused`, `heart`, `rocket`, `eyes`. A user has
//! each reaction once per target (the issue itself or one comment); reacting twice, or taking back a
//! reaction one does not have, changes nothing and publishes nothing. A **group** ([`ReactionGroup`])
//! holds the reaction, how many users chose it, whether the actor did and the first
//! [`REACTION_USERS_MAX`] of them by time. Pull requests share the issue tables, so the same services
//! will serve them (the unit of the item's kind decides).
//!
//! Reactions are not part of the timeline and do not move `updated_at`. Events:
//! [`Event::IssueReactionAdded`], [`Event::IssueReactionRemoved`].
//!
//! Who may do what is decided in `policy.rs`; a scan in `tests/issues_extras.rs` proves that every public
//! function of this file calls the access check.

use cove_store::ids::{CommentId, UserId};
use cove_store::issues as issue_store;
use cove_store::reactions as store;
use serde::{Deserialize, Serialize};

use super::{IssueRef, IssueUser, kinds, load_issue, policy, read_issue};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::repos::RepoRef;
use crate::events::{Event, IssueChange, IssueReactionChange};
use crate::uow::UnitOfWork;

/// The most users listed in one [`ReactionGroup`]; its `count` has the whole number.
pub const REACTION_USERS_MAX: u32 = 20;
/// The most comments [`list_conversation_reactions`] answers for at once.
pub const REACTION_COMMENTS_MAX: usize = 200;

/// A reaction of Gitea's set. In JSON the names `+1`, `-1`, `laugh`, `hooray`, `confused`, `heart`,
/// `rocket`, `eyes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Reaction {
    /// Thumbs up.
    #[serde(rename = "+1")]
    Plus,
    /// Thumbs down.
    #[serde(rename = "-1")]
    Minus,
    /// Laughing.
    #[serde(rename = "laugh")]
    Laugh,
    /// Party popper.
    #[serde(rename = "hooray")]
    Hooray,
    /// Confused.
    #[serde(rename = "confused")]
    Confused,
    /// Heart.
    #[serde(rename = "heart")]
    Heart,
    /// Rocket.
    #[serde(rename = "rocket")]
    Rocket,
    /// Eyes.
    #[serde(rename = "eyes")]
    Eyes,
}

/// The reactions in the order groups are listed.
pub const REACTIONS: [Reaction; 8] = [
    Reaction::Plus,
    Reaction::Minus,
    Reaction::Laugh,
    Reaction::Hooray,
    Reaction::Confused,
    Reaction::Heart,
    Reaction::Rocket,
    Reaction::Eyes,
];

impl Reaction {
    /// The name as stored and as in JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plus => "+1",
            Self::Minus => "-1",
            Self::Laugh => "laugh",
            Self::Hooray => "hooray",
            Self::Confused => "confused",
            Self::Heart => "heart",
            Self::Rocket => "rocket",
            Self::Eyes => "eyes",
        }
    }

    /// The reaction named `name` (`None` for a name outside the set).
    pub fn parse(name: &str) -> Option<Self> {
        REACTIONS.into_iter().find(|reaction| reaction.as_str() == name)
    }
}

/// What is reacted to: an issue (`comment` `None`) or one of its comments.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReactionTarget {
    /// The issue.
    pub issue: IssueRef,
    /// The comment; `None`: the issue itself.
    #[serde(default)]
    pub comment: Option<CommentId>,
}

/// One reaction on a target: how many chose it and who.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ReactionGroup {
    /// The reaction.
    pub reaction: Reaction,
    /// How many users chose it.
    pub count: u64,
    /// Whether the actor did.
    pub reacted: bool,
    /// The first [`REACTION_USERS_MAX`] users by time.
    pub users: Vec<IssueUser>,
}

/// The reactions of one target, in the order of [`REACTIONS`] (reactions nobody chose are left out).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TargetReactions {
    /// The comment; `None`: the issue itself.
    pub comment: Option<CommentId>,
    /// The groups.
    pub groups: Vec<ReactionGroup>,
}

/// The groups of `targets` of an issue, read inside `reader` (a pool or a transaction is decided by the
/// two callers below through the closure of rows).
fn assemble(
    targets: &[Option<CommentId>],
    counts: Vec<store::CountRow>,
    users: Vec<store::ReactionUserRow>,
    mine: Vec<(Option<CommentId>, String)>,
) -> Vec<TargetReactions> {
    targets
        .iter()
        .map(|target| {
            let groups = REACTIONS
                .into_iter()
                .filter_map(|reaction| {
                    let count = counts
                        .iter()
                        .find(|row| row.comment_id == *target && row.reaction == reaction.as_str())?
                        .count;
                    Some(ReactionGroup {
                        reaction,
                        count: u64::try_from(count).unwrap_or(0),
                        reacted: mine
                            .iter()
                            .any(|(comment, name)| comment == target && name == reaction.as_str()),
                        users: users
                            .iter()
                            .filter(|row| row.comment_id == *target && row.reaction == reaction.as_str())
                            .map(|row| IssueUser {
                                id: row.user_id,
                                name: row.name.clone(),
                                display_name: row.display_name.clone(),
                            })
                            .collect(),
                    })
                })
                .collect();
            TargetReactions {
                comment: *target,
                groups,
            }
        })
        .collect()
}

/// Whether the entry is a comment of the issue.
fn is_comment(entry: Option<issue_store::TimelineRow>) -> Result<(), Error> {
    entry
        .filter(|entry| entry.kind == kinds::COMMENT)
        .map(|_| ())
        .ok_or(Error::NotFound)
}

/// The groups of one target inside a command.
async fn groups_in_tx(
    uow: &mut UnitOfWork,
    issue: cove_store::ids::IssueId,
    comment: Option<CommentId>,
    me: Option<UserId>,
) -> Result<Vec<ReactionGroup>, Error> {
    let targets = [comment];
    let counts = store::counts(uow.tx(), issue, &targets).await?;
    let users = store::users(uow.tx(), issue, &targets, REACTION_USERS_MAX).await?;
    let mine = match me {
        Some(me) => store::of_user(uow.tx(), issue, &targets, me).await?,
        None => Vec::new(),
    };
    Ok(assemble(&targets, counts, users, mine)
        .into_iter()
        .flat_map(|target| target.groups)
        .collect())
}

/// Reacts to an issue or a comment and returns the reactions of the target now. Reacting with a reaction
/// one chose already changes nothing.
///
/// Errors: `NotFound` (also a comment of another issue), `Unauthenticated`, `Forbidden`; `Conflict`
/// [`codes::REPOSITORY_ARCHIVED`] and [`codes::CONVERSATION_LOCKED`] (not a collaborator). Publishes
/// [`Event::IssueReactionAdded`] when the reaction is new.
pub async fn add_reaction(
    ctx: &Ctx,
    actor: &Actor,
    target: ReactionTarget,
    reaction: Reaction,
) -> Result<Vec<ReactionGroup>, Error> {
    change(ctx, actor, target, reaction, true).await
}

/// Takes a reaction back and returns the reactions of the target now. A reaction one did not choose
/// changes nothing.
///
/// Errors: as for [`add_reaction`]. Publishes [`Event::IssueReactionRemoved`] when one was taken back.
pub async fn remove_reaction(
    ctx: &Ctx,
    actor: &Actor,
    target: ReactionTarget,
    reaction: Reaction,
) -> Result<Vec<ReactionGroup>, Error> {
    change(ctx, actor, target, reaction, false).await
}

async fn change(
    ctx: &Ctx,
    actor: &Actor,
    target: ReactionTarget,
    reaction: Reaction,
    add: bool,
) -> Result<Vec<ReactionGroup>, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = crate::repos::access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &target.issue).await?;
    let user = policy::take_part(actor, &granted, kind.unit(), super::is_locked(&row))?;
    if let Some(comment) = target.comment {
        is_comment(issue_store::get_entry(uow.tx(), row.id, comment).await?)?;
    }
    let now = uow.now();
    let changed = if add {
        store::insert(uow.tx(), row.id, target.comment, user, reaction.as_str(), now).await?
    } else {
        store::delete(uow.tx(), row.id, target.comment, user, reaction.as_str()).await?
    };
    if changed {
        let change = IssueReactionChange::new(
            IssueChange::new(row.repository_id, row.id, row.number),
            target.comment,
            user,
            reaction,
        );
        uow.publish(if add {
            Event::IssueReactionAdded(change)
        } else {
            Event::IssueReactionRemoved(change)
        });
    }
    let groups = groups_in_tx(&mut uow, row.id, target.comment, Some(user)).await?;
    uow.commit().await?;
    Ok(groups)
}

/// The reactions of an issue or one of its comments, grouped. Whoever may read the issue.
///
/// Errors: `NotFound` (also a comment of another issue), `Unauthenticated`, `Forbidden`.
pub async fn list_reactions(
    ctx: &Ctx,
    actor: &Actor,
    target: ReactionTarget,
) -> Result<Vec<ReactionGroup>, Error> {
    let found = conversation(ctx, actor, target.issue, &[target.comment], true).await?;
    Ok(found.into_iter().flat_map(|target| target.groups).collect())
}

/// The reactions of the issue itself and of the given comments (at most [`REACTION_COMMENTS_MAX`]) in a
/// fixed number of queries: first the issue, then the comments in the order given. Whoever may read the
/// issue.
///
/// Errors: `NotFound` (also a comment of another issue), `Unauthenticated`, `Forbidden`; `Invalid` on
/// `comments` (`too_long`).
pub async fn list_conversation_reactions(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    comments: &[CommentId],
) -> Result<Vec<TargetReactions>, Error> {
    if comments.len() > REACTION_COMMENTS_MAX {
        return Err(Error::invalid("comments", codes::TOO_LONG));
    }
    let mut targets = vec![None];
    targets.extend(comments.iter().copied().map(Some));
    conversation(ctx, actor, issue, &targets, false).await
}

async fn conversation(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    targets: &[Option<CommentId>],
    check: bool,
) -> Result<Vec<TargetReactions>, Error> {
    let mut resolver = crate::repos::access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let reader = ctx.store().reader();
    if check {
        for comment in targets.iter().flatten() {
            is_comment(issue_store::get_entry(reader, row.id, *comment).await?)?;
        }
    }
    let counts = store::counts(reader, row.id, targets).await?;
    let users = store::users(reader, row.id, targets, REACTION_USERS_MAX).await?;
    let mine = match actor.user_id() {
        Some(me) => store::of_user(reader, row.id, targets, me).await?,
        None => Vec::new(),
    };
    Ok(assemble(targets, counts, users, mine))
}

/// The issue a comment belongs to, as an [`IssueRef`] of the repository `repo`, for interfaces whose paths
/// name the comment but not the issue (Gitea's `/issues/comments/{id}`). The comment must be in `repo`.
///
/// This checks no permission: the service called with the result does (a comment of a repository the
/// actor cannot read answers `NotFound` there; one of another repository answers `NotFound` here).
///
/// Errors: `NotFound`.
pub async fn comment_issue_ref(ctx: &Ctx, repo: RepoRef, comment: CommentId) -> Result<IssueRef, Error> {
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
    Ok(IssueRef::new(RepoRef::Id(row.repository_id), row.number))
}
