//! The controls of the issue page that come with E10.15 to E10.16: reaction bars on the issue and its
//! comments, and (E10.16) pin, lock and due date. The forms post to routes of this module, which call the
//! services and send the browser back to the page; a refusal is shown on the page again
//! (`issue_page::finish`). Who may do what is decided by the services; the page only hides controls.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use cove_auth_web::SignedInUser;
use cove_core::issues::{
    self, Issue, IssueRef, LockReason, Reaction, ReactionGroup, ReactionTarget, TargetReactions,
};
use cove_core::repos::RepoRef;
use cove_core::{CommentId, Ctx, Error, Timestamp, codes};

use super::issue_page::{Loc, finish};
use crate::i18n;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/issues/{number}/react", post(react))
        .route("/{owner}/{repo}/issues/{number}/pin", post(pin))
        .route("/{owner}/{repo}/issues/{number}/lock", post(lock))
        .route("/{owner}/{repo}/issues/{number}/due", post(due))
}

/// The emoji of a reaction.
fn emoji(reaction: Reaction) -> &'static str {
    match reaction {
        Reaction::Plus => "\u{1F44D}",
        Reaction::Minus => "\u{1F44E}",
        Reaction::Laugh => "\u{1F604}",
        Reaction::Hooray => "\u{1F389}",
        Reaction::Confused => "\u{1F615}",
        Reaction::Heart => "\u{2764}\u{FE0F}",
        Reaction::Rocket => "\u{1F680}",
        Reaction::Eyes => "\u{1F440}",
    }
}

/// The message key of a reaction's name.
fn name_key(reaction: Reaction) -> &'static str {
    match reaction {
        Reaction::Plus => "reaction.plus1",
        Reaction::Minus => "reaction.minus1",
        Reaction::Laugh => "reaction.laugh",
        Reaction::Hooray => "reaction.hooray",
        Reaction::Confused => "reaction.confused",
        Reaction::Heart => "reaction.heart",
        Reaction::Rocket => "reaction.rocket",
        Reaction::Eyes => "reaction.eyes",
    }
}

/// A reaction button: shows the count and toggles the viewer's own reaction.
pub(crate) struct ReactionChip {
    /// The reaction as posted (`+1`, ...).
    pub name: &'static str,
    pub emoji: &'static str,
    /// The localized name, for the tooltip and the accessible name.
    pub label: String,
    pub count: u64,
    pub mine: bool,
    /// Who reacted, for the tooltip.
    pub who: String,
    /// What a click does: `add` or `remove`.
    pub action: &'static str,
    pub pressed: &'static str,
}

/// A reaction bar: the reactions given, and for signed-in viewers a menu with all of them.
pub(crate) struct ReactionBar {
    /// Where the forms post.
    pub url: String,
    /// The comment's id; empty for the issue itself.
    pub comment: String,
    /// `react-issue` or `react-<id>`.
    pub id: String,
    pub given: Vec<ReactionChip>,
    /// Every reaction of the set (the menu), empty when the viewer may not react.
    pub menu: Vec<ReactionChip>,
    pub can_react: bool,
}

/// A bar without reactions (a placeholder while the real ones are moved into their comments).
pub(crate) fn empty_bar() -> ReactionBar {
    bar("", None, None, false)
}

fn chip(reaction: Reaction, group: Option<&ReactionGroup>) -> ReactionChip {
    let mine = group.is_some_and(|g| g.reacted);
    ReactionChip {
        name: reaction.as_str(),
        emoji: emoji(reaction),
        label: i18n::t(name_key(reaction)).into_owned(),
        count: group.map_or(0, |g| g.count),
        mine,
        who: group.map_or_else(String::new, |g| {
            let names: Vec<&str> = g.users.iter().map(|u| u.name.as_str()).collect();
            let more = usize::try_from(g.count)
                .unwrap_or(usize::MAX)
                .saturating_sub(names.len());
            let text = names.join(", ");
            if more > 0 {
                i18n::tf2("reaction.and_more", "names", &text, "more", &more.to_string())
            } else {
                text
            }
        }),
        action: if mine { "remove" } else { "add" },
        pressed: if mine { "true" } else { "false" },
    }
}

fn bar(
    base: &str,
    comment: Option<CommentId>,
    found: Option<&TargetReactions>,
    can_react: bool,
) -> ReactionBar {
    let groups: &[ReactionGroup] = found.map_or(&[], |t| t.groups.as_slice());
    let given = groups.iter().map(|g| chip(g.reaction, Some(g))).collect();
    let menu = if can_react {
        issues::REACTIONS
            .into_iter()
            .map(|reaction| chip(reaction, groups.iter().find(|g| g.reaction == reaction)))
            .collect()
    } else {
        Vec::new()
    };
    ReactionBar {
        url: format!("{base}/react"),
        comment: comment.map(|id| id.get().to_string()).unwrap_or_default(),
        id: comment.map_or_else(|| "react-issue".to_owned(), |id| format!("react-{}", id.get())),
        given,
        menu,
        can_react,
    }
}

/// The bars of the issue and of the given comments, in this order: one query set for the page.
pub(crate) async fn bars(
    ctx: &Ctx,
    actor: &cove_core::Actor,
    reference: &IssueRef,
    base: &str,
    comments: &[CommentId],
    can_react: bool,
) -> (ReactionBar, Vec<ReactionBar>) {
    let found = issues::list_conversation_reactions(ctx, actor, reference.clone(), comments)
        .await
        .unwrap_or_default();
    let of_issue = bar(base, None, found.iter().find(|t| t.comment.is_none()), can_react);
    let of_comments = comments
        .iter()
        .map(|id| {
            bar(
                base,
                Some(*id),
                found.iter().find(|t| t.comment == Some(*id)),
                can_react,
            )
        })
        .collect();
    (of_issue, of_comments)
}

async fn react(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some(number) = number.parse::<i64>().ok().filter(|n| *n > 0) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(fields) = serde_urlencoded::from_bytes::<Vec<(String, String)>>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let get = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, v)| v.as_str())
    };
    let Some(reaction) = Reaction::parse(get("reaction")) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let comment = match get("comment") {
        "" => None,
        raw => match raw.parse::<i64>() {
            Ok(id) if id > 0 => Some(CommentId::new(id)),
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    let path = format!("/{owner}/{name}/issues/{number}");
    let target = ReactionTarget {
        issue: IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number),
        comment,
    };
    let result = if get("action") == "remove" {
        issues::remove_reaction(&ctx, user.actor(), target, reaction).await
    } else {
        issues::add_reaction(&ctx, user.actor(), target, reaction).await
    };
    let anchor = comment.map_or_else(|| "issue-body".to_owned(), |id| format!("comment-{}", id.get()));
    finish(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result.map(|_: Vec<ReactionGroup>| Some(anchor)),
        None,
    )
    .await
}

// ---------------------------------------------------------------------------------------------------
// Pin, lock and due date (E10.16)

/// A due date as the page shows it.
pub(crate) struct DueView {
    /// The date in the viewer's language.
    pub text: String,
    /// The exact time, for the tooltip.
    pub title: String,
    pub overdue: bool,
    /// `YYYY-MM-DD`, the value of the date field.
    pub value: String,
}

/// The due date of a time (unix milliseconds in `due`), overdue as the issue says.
pub(crate) fn due_view(due: Option<Timestamp>, overdue: bool) -> Option<DueView> {
    due.map(|at| {
        let secs = at.as_unix_millis().div_euclid(1000);
        DueView {
            text: i18n::date(secs),
            title: i18n::datetime(secs),
            overdue,
            value: at.to_string().chars().take(10).collect(),
        }
    })
}

/// One reason of the lock form.
pub(crate) struct ReasonOption {
    pub value: &'static str,
    pub label: String,
    pub selected: bool,
}

/// The reasons of the lock form, `current` selected.
pub(crate) fn reason_options(current: Option<LockReason>) -> Vec<ReasonOption> {
    [
        (LockReason::OffTopic, "lock.off_topic"),
        (LockReason::TooHeated, "lock.too_heated"),
        (LockReason::Resolved, "lock.resolved"),
        (LockReason::Spam, "lock.spam"),
    ]
    .into_iter()
    .map(|(reason, key)| ReasonOption {
        value: reason.as_str(),
        label: i18n::t(key).into_owned(),
        selected: current == Some(reason),
    })
    .collect()
}

/// The words for a lock reason.
pub(crate) fn reason_label(reason: LockReason) -> String {
    i18n::t(match reason {
        LockReason::OffTopic => "lock.off_topic",
        LockReason::TooHeated => "lock.too_heated",
        LockReason::Resolved => "lock.resolved",
        LockReason::Spam => "lock.spam",
    })
    .into_owned()
}

/// What a flag form needs of the request: the number, the parsed fields.
fn fields(number: &str, body: &Bytes) -> Option<(i64, Vec<(String, String)>)> {
    let number = number.parse::<i64>().ok().filter(|n| *n > 0)?;
    let fields = serde_urlencoded::from_bytes::<Vec<(String, String)>>(body).ok()?;
    Some((number, fields))
}

fn field<'a>(fields: &'a [(String, String)], key: &str) -> &'a str {
    fields
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

/// Sends the browser back to the sidebar of the page, or shows the refusal.
async fn back(
    ctx: &Ctx,
    user: &SignedInUser,
    headers: &HeaderMap,
    loc: &Loc<'_>,
    result: Result<Issue, Error>,
) -> Response {
    finish(
        ctx,
        user,
        headers,
        loc,
        result.map(|_| Some("sidebar".to_owned())),
        None,
    )
    .await
}

async fn pin(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some((number, fields)) = fields(&number, &body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/issues/{number}");
    let reference = IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number);
    let result = if field(&fields, "action") == "unpin" {
        issues::unpin_issue(&ctx, user.actor(), reference).await
    } else {
        issues::pin_issue(&ctx, user.actor(), reference, None).await
    };
    back(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result,
    )
    .await
}

async fn lock(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some((number, fields)) = fields(&number, &body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/issues/{number}");
    let reference = IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number);
    let result = if field(&fields, "action") == "unlock" {
        issues::unlock_issue(&ctx, user.actor(), reference).await
    } else {
        let reason = match field(&fields, "reason") {
            "" => None,
            text => match LockReason::parse(text) {
                Some(reason) => Some(reason),
                None => return StatusCode::BAD_REQUEST.into_response(),
            },
        };
        issues::lock_issue(&ctx, user.actor(), reference, reason).await
    };
    back(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result,
    )
    .await
}

async fn due(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    headers: HeaderMap,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let Some((number, fields)) = fields(&number, &body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = format!("/{owner}/{name}/issues/{number}");
    let reference = IssueRef::new(RepoRef::name(owner.clone(), name.clone()), number);
    let wanted = match (field(&fields, "action"), field(&fields, "due").trim()) {
        ("clear", _) => Ok(None),
        (_, "") => Err(Error::invalid("due", codes::REQUIRED)),
        // The date field gives `YYYY-MM-DD`: the due time is the start of that day (UTC).
        (_, date) => format!("{date}T00:00:00Z")
            .parse::<Timestamp>()
            .map(Some)
            .map_err(|_| Error::invalid("due", codes::INVALID)),
    };
    let result = match wanted {
        Ok(wanted) => issues::set_due_date(&ctx, user.actor(), reference, wanted).await,
        Err(error) => Err(error),
    };
    back(
        &ctx,
        &user,
        &headers,
        &Loc::new(&owner, &name, number, &path),
        result,
    )
    .await
}
