//! The page of one issue (E10.11): `/{owner}/{repo}/issues/{number}` with the title, the state, the
//! conversation timeline (comments in Markdown, events of labels, milestone, assignees, state, title and
//! references), the comment form and the sidebar, and the forms that change them. Every form is a real
//! form that works without JavaScript; `editor.js` adds the toolbar, the preview and the completion.
//!
//! Who may do what is decided by the services; the page only hides controls the viewer cannot use
//! (`can_write` of the repository header, the author of the issue or comment).

use std::collections::BTreeMap;

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::issues::{
    self, AssigneeChange, CreateComment, EditComment, IssueRef, IssueState, IssueUser, LabelRef,
    MilestoneRef, StateReason, TimelineEntry, TimelineEvent, UpdateIssue,
};
use cove_core::notifications::{self, IssueSubscription, SubscriptionState};
use cove_core::pulls;
use cove_core::users::UserRef;
use cove_core::{CommentId, Ctx, Error, PageRequest, Timestamp};

use super::issue_extras::{self, DueView, ReactionBar, ReasonOption};
use super::issue_list::Chip;
use super::issues::{LabelOption, MilestoneOption};
use super::markup::{self, Targets};
use super::pull_page;
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use super::{label_css, repo_header::FormErrors};
use crate::i18n;
use crate::render;

/// Timeline entries per page.
const TIMELINE_PAGE: u32 = 30;
/// The most labels and milestones the sidebar offers.
const OPTIONS_MAX: u32 = 100;
const MAX_BODY_BYTES: usize = 256 * 1024;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/issues/{number}", get(show))
        .route("/{owner}/{repo}/pulls/{number}", get(show_pull))
        .route("/{owner}/{repo}/issues/{number}/comment", post(comment))
        .route("/{owner}/{repo}/issues/{number}/title", post(title))
        .route("/{owner}/{repo}/issues/{number}/state", post(state))
        .route("/{owner}/{repo}/issues/{number}/labels", post(labels))
        .route("/{owner}/{repo}/issues/{number}/milestone", post(milestone))
        .route("/{owner}/{repo}/issues/{number}/assignees", post(assignees))
        .route(
            "/{owner}/{repo}/issues/{number}/comments/{id}/edit",
            post(edit_comment),
        )
        .route(
            "/{owner}/{repo}/issues/{number}/comments/{id}/delete",
            get(delete_page).post(delete_comment),
        )
}

// ---------------------------------------------------------------------------------------------------
// The view

pub(crate) struct Person {
    pub(crate) name: String,
    pub(crate) avatar: String,
}

impl Person {
    pub(crate) fn of(user: &IssueUser) -> Person {
        Person {
            avatar: format!("/-/avatar/{}", user.name),
            name: user.name.clone(),
        }
    }
}

struct CommentView {
    edit_id: String,
    author: String,
    avatar: String,
    when: String,
    when_title: String,
    edited: Option<String>,
    history_url: String,
    html: String,
    raw: String,
    can_edit: bool,
    edit_action: String,
    delete_url: String,
    reactions: ReactionBar,
}

struct EventView {
    icon: &'static str,
    actor: String,
    verb: String,
    chip: Option<Chip>,
    target: Option<String>,
    target_url: Option<String>,
    when: String,
    when_title: String,
}

struct MilestoneLink {
    title: String,
    url: String,
}

struct EntryView {
    anchor: String,
    comment: Option<CommentView>,
    event: Option<EventView>,
    /// A submitted review or a reply on a thread (pull requests).
    review: Option<pull_page::ReviewCard>,
}

/// What a refused form brings back to the page.
#[derive(Default)]
pub(crate) struct Extra {
    pub(crate) comment_draft: String,
    pub(crate) comment_error: Option<String>,
    pub(crate) general_error: Option<String>,
    /// A refused merge or branch update of a pull request: the text and the conflicting files.
    pub(crate) merge_notice: Option<pull_page::MergeNotice>,
}

impl Extra {
    fn refused(&self) -> bool {
        self.comment_error.is_some() || self.general_error.is_some() || self.merge_notice.is_some()
    }
}

/// The subscribe control of the sidebar (E13.7).
struct SubscribeView {
    text: String,
    /// `subscribe` or `unsubscribe`: what the button posts.
    action: &'static str,
    button: String,
}

fn subscribe_view(subscription: &IssueSubscription) -> SubscribeView {
    let reason = |source: Option<&str>| match source {
        Some("author") => i18n::t("subscribe.because_author"),
        Some("commenter") => i18n::t("subscribe.because_commenter"),
        Some("mentioned") => i18n::t("subscribe.because_mentioned"),
        Some("assigned") => i18n::t("subscribe.because_assigned"),
        Some("reviewer") => i18n::t("subscribe.because_reviewer"),
        _ => i18n::t("subscribe.because_manual"),
    };
    let (text, action) = match subscription.state {
        SubscriptionState::Following => (
            i18n::tf(
                "subscribe.following",
                "reason",
                &reason(subscription.source.as_deref()),
            ),
            "unsubscribe",
        ),
        SubscriptionState::Muted => (i18n::t("subscribe.muted").into_owned(), "subscribe"),
        SubscriptionState::NotFollowing if subscription.notified => {
            (i18n::t("subscribe.watching").into_owned(), "unsubscribe")
        }
        SubscriptionState::NotFollowing => (i18n::t("subscribe.not_following").into_owned(), "subscribe"),
    };
    SubscribeView {
        text,
        action,
        button: i18n::t(if action == "subscribe" {
            "subscribe.subscribe"
        } else {
            "subscribe.unsubscribe"
        })
        .into_owned(),
    }
}

#[derive(Template)]
#[template(path = "pages/issues/show.html")]
struct ShowPage {
    shell: Shell,
    repo: RepoHeader,
    subscribe: Option<SubscribeView>,
    css: Option<String>,
    number: i64,
    title: String,
    page_title: String,
    open: bool,
    state_label: String,
    state_reason: Option<String>,
    meta: String,
    author: Option<Person>,
    body_html: String,
    body_edited: Option<String>,
    body_history_url: String,
    issue_reactions: ReactionBar,
    pinned: bool,
    locked: bool,
    lock_note: Option<String>,
    lock_reasons: Vec<ReasonOption>,
    can_comment: bool,
    due: Option<DueView>,
    entries: Vec<EntryView>,
    next_url: Option<String>,
    first_url: Option<String>,
    signed_in: bool,
    sign_in_url: String,
    can_triage: bool,
    can_organize: bool,
    base: String,
    labels: Vec<Chip>,
    label_opts: Vec<LabelOption>,
    milestone: Option<MilestoneLink>,
    milestone_opts: Vec<MilestoneOption>,
    assignees: Vec<Person>,
    participants: Vec<Person>,
    comment_draft: String,
    comment_error: Option<String>,
    general_error: Option<String>,
    repo_path: String,
    planning: super::issue_planning::Sidebar,
    /// What makes the page a pull request page (E11.23): tabs, merge box, reviewers.
    pull: Option<pull_page::PullPage>,
}

pub(crate) fn when(time: Timestamp) -> (String, String) {
    let secs = time.as_unix_millis() / 1000;
    (i18n::ago(secs), i18n::datetime(secs))
}

pub(crate) fn parse_number(raw: &str) -> Option<i64> {
    raw.parse::<i64>().ok().filter(|n| *n > 0)
}

/// The verb of an event (and what it points at) in the viewer's language.
fn event_view(
    entry: &TimelineEntry,
    colors: &BTreeMap<i64, String>,
    header: &RepoHeader,
) -> Option<EventView> {
    let (ago, title) = when(entry.created_at);
    let actor = entry
        .actor
        .as_ref()
        .map_or_else(|| i18n::t("issues.ghost").into_owned(), |user| user.name.clone());
    let chip = |name: &str, id: Option<i64>| Chip {
        name: name.to_owned(),
        class: id
            .and_then(|id| colors.get(&id))
            .map(|color| label_css::class(color))
            .unwrap_or_default(),
    };
    let person = |user: &Option<IssueUser>| {
        user.as_ref()
            .map_or_else(|| i18n::t("issues.ghost").into_owned(), |user| user.name.clone())
    };
    let mut view = EventView {
        icon: "circle-dot",
        actor,
        verb: String::new(),
        chip: None,
        target: None,
        target_url: None,
        when: ago,
        when_title: title,
    };
    match &entry.event {
        TimelineEvent::Comment { .. } => return None,
        TimelineEvent::Closed { reason } => {
            view.icon = "circle-check";
            view.verb = i18n::t(match reason {
                StateReason::Completed => "issue.ev_closed_completed",
                StateReason::NotPlanned => "issue.ev_closed_not_planned",
                StateReason::Duplicate => "issue.ev_closed_duplicate",
            })
            .into_owned();
        }
        TimelineEvent::Reopened => {
            view.verb = i18n::t("issue.ev_reopened").into_owned();
        }
        TimelineEvent::TitleChanged { from, to } => {
            view.icon = "pencil";
            view.verb = i18n::tf2("issue.ev_title", "from", from, "to", to);
        }
        TimelineEvent::LabelAdded { label, label_id, .. } => {
            view.icon = "tag";
            view.verb = i18n::t("issue.ev_label_added").into_owned();
            view.chip = Some(chip(label, label_id.map(i64::from)));
        }
        TimelineEvent::LabelRemoved { label, label_id, .. } => {
            view.icon = "tag";
            view.verb = i18n::t("issue.ev_label_removed").into_owned();
            view.chip = Some(chip(label, label_id.map(i64::from)));
        }
        TimelineEvent::Milestoned {
            milestone,
            milestone_id,
        } => {
            view.icon = "clock";
            view.verb = i18n::t("issue.ev_milestoned").into_owned();
            view.target = Some(milestone.clone());
            view.target_url = milestone_id.map(|id| header.path(&format!("/milestones/{}", id.get())));
        }
        TimelineEvent::Demilestoned {
            milestone,
            milestone_id,
        } => {
            view.icon = "clock";
            view.verb = i18n::t("issue.ev_demilestoned").into_owned();
            view.target = Some(milestone.clone());
            view.target_url = milestone_id.map(|id| header.path(&format!("/milestones/{}", id.get())));
        }
        TimelineEvent::ProjectAdded { project, .. } => {
            view.icon = "folder";
            view.verb = i18n::t("issue.ev_project_added").into_owned();
            view.target = Some(project.clone());
        }
        TimelineEvent::ProjectRemoved { project, .. } => {
            view.icon = "folder";
            view.verb = i18n::t("issue.ev_project_removed").into_owned();
            view.target = Some(project.clone());
        }
        TimelineEvent::ProjectMoved {
            project, from, to, ..
        } => {
            view.icon = "folder";
            view.verb = i18n::tf2("issue.ev_project_moved", "from", from, "to", to);
            view.target = Some(project.clone());
        }
        TimelineEvent::Assigned { assignee } => {
            view.icon = "user";
            view.verb = i18n::t("issue.ev_assigned").into_owned();
            view.target = Some(person(assignee));
        }
        TimelineEvent::Unassigned { assignee } => {
            view.icon = "user";
            view.verb = i18n::t("issue.ev_unassigned").into_owned();
            view.target = Some(person(assignee));
        }
        TimelineEvent::Pinned => {
            view.icon = "star";
            view.verb = i18n::t("issue.ev_pinned").into_owned();
        }
        TimelineEvent::Unpinned => {
            view.icon = "star";
            view.verb = i18n::t("issue.ev_unpinned").into_owned();
        }
        TimelineEvent::Locked { reason } => {
            view.icon = "lock";
            view.verb = match reason {
                Some(reason) => i18n::tf(
                    "issue.ev_locked_because",
                    "reason",
                    &issue_extras::reason_label(*reason),
                ),
                None => i18n::t("issue.ev_locked").into_owned(),
            };
        }
        TimelineEvent::Unlocked => {
            view.icon = "lock";
            view.verb = i18n::t("issue.ev_unlocked").into_owned();
        }
        TimelineEvent::DueChanged { to, .. } => {
            view.icon = "clock";
            match to {
                Some(to) => {
                    view.verb = i18n::t("issue.ev_due_set").into_owned();
                    view.target = Some(i18n::date(to.as_unix_millis().div_euclid(1000)));
                }
                None => view.verb = i18n::t("issue.ev_due_removed").into_owned(),
            }
        }
        TimelineEvent::Referenced { source } => {
            view.icon = "git-commit-horizontal";
            view.verb = i18n::t("issue.ev_referenced").into_owned();
            view.target = Some(format!(
                "{}/{}#{} {}",
                source.owner, source.repository, source.number, source.title
            ));
            let fragment = source
                .comment
                .map(|id| format!("#comment-{}", id.get()))
                .unwrap_or_default();
            view.target_url = Some(format!(
                "/{}/{}/issues/{}{fragment}",
                source.owner, source.repository, source.number
            ));
        }
        TimelineEvent::CommitReferenced {
            owner,
            repository,
            commit,
            summary,
            action,
        } => {
            view.icon = "git-commit-horizontal";
            view.verb = i18n::t(match action {
                issues::CommitAction::Close => "issue.ev_commit_closed",
                issues::CommitAction::Reopen => "issue.ev_commit_reopened",
                _ => "issue.ev_commit_referenced",
            })
            .into_owned();
            let short = commit.get(..7).unwrap_or(commit);
            view.target = Some(format!("{owner}/{repository}@{short} {summary}"));
        }
        TimelineEvent::PullPushed { to, commits, .. } => {
            view.icon = "git-commit-horizontal";
            view.verb = i18n::tn("pulls.ev_pushed", i64::try_from(*commits).unwrap_or(i64::MAX));
            view.target = Some(short(to).to_owned());
            view.target_url = Some(header.path(&format!("/commit/{to}")));
        }
        TimelineEvent::PullForcePushed { from, to } => {
            view.icon = "git-commit-horizontal";
            view.verb = i18n::tf2("pulls.ev_force_pushed", "from", short(from), "to", short(to));
            view.target_url = Some(header.path(&format!("/commit/{to}")));
            view.target = Some(short(to).to_owned());
        }
        TimelineEvent::PullHeadDeleted { branch } => {
            view.icon = "git-branch";
            view.verb = i18n::t("pulls.ev_head_deleted").into_owned();
            view.target = Some(branch.clone());
        }
        TimelineEvent::PullHeadRestored { branch } => {
            view.icon = "git-branch";
            view.verb = i18n::t("pulls.ev_head_restored").into_owned();
            view.target = Some(branch.clone());
        }
        TimelineEvent::PullBaseChanged { from, to } => {
            view.icon = "git-branch";
            view.verb = i18n::tf2("pulls.ev_base_changed", "from", from, "to", to);
        }
        TimelineEvent::PullMerged { style, commit } => {
            view.icon = "git-merge";
            view.verb = i18n::tf("pulls.ev_merged", "style", &pull_page::style_label(style));
            view.target = Some(short(commit).to_owned());
            view.target_url = Some(header.path(&format!("/commit/{commit}")));
        }
        TimelineEvent::PullConvertedToDraft => {
            view.icon = "git-pull-request";
            view.verb = i18n::t("pulls.ev_to_draft").into_owned();
        }
        TimelineEvent::PullReadyForReview => {
            view.icon = "git-pull-request";
            view.verb = i18n::t("pulls.ev_ready").into_owned();
        }
        TimelineEvent::ReviewDismissed {
            reviewer, message, ..
        } => {
            view.icon = "x";
            view.verb = i18n::tf("pulls.ev_dismissed", "who", &person(reviewer));
            if !message.is_empty() {
                view.target = Some(message.clone());
            }
        }
        TimelineEvent::ReviewRequested { reviewer, team } => {
            view.icon = "user";
            view.verb = i18n::t("pulls.ev_requested").into_owned();
            view.target = Some(team.clone().unwrap_or_else(|| person(reviewer)));
        }
        TimelineEvent::ReviewRequestRemoved { reviewer, team } => {
            view.icon = "user";
            view.verb = i18n::t("pulls.ev_request_removed").into_owned();
            view.target = Some(team.clone().unwrap_or_else(|| person(reviewer)));
        }
        _ => return None,
    }
    Some(view)
}

/// The first characters of a commit id.
pub(crate) fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// Which issue a request is about: owner, repository, number and the path of the page.
#[derive(Clone, Copy)]
pub(crate) struct Loc<'a> {
    owner: &'a str,
    name: &'a str,
    number: i64,
    path: &'a str,
    want: Want,
}

/// What kind of thing the URL of a page asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Want {
    /// `/issues/{n}`: a pull request is redirected to `/pulls/{n}`.
    Issue,
    /// `/pulls/{n}`: an issue is redirected to `/issues/{n}`.
    Pull,
    /// A form that shows its page again: whatever the number is.
    Either,
}

impl<'a> Loc<'a> {
    pub(crate) fn new(owner: &'a str, name: &'a str, number: i64, path: &'a str) -> Self {
        Loc {
            owner,
            name,
            number,
            path,
            want: Want::Either,
        }
    }

    pub(crate) fn wanting(mut self, want: Want) -> Self {
        self.want = want;
        self
    }
}

/// The page of the other kind with the same number and query.
fn same_page(header: &RepoHeader, segment: &str, number: i64, path: &str) -> String {
    let query = path
        .split_once('?')
        .map(|(_, q)| format!("?{q}"))
        .unwrap_or_default();
    header.path(&format!("/{segment}/{number}{query}"))
}

/// Builds the page and renders it; a refused form (`extra`) gives status 422.
pub(crate) async fn build(
    ctx: &Ctx,
    viewer: &Viewer,
    loc: &Loc<'_>,
    cursor: Option<String>,
    extra: Extra,
) -> Response {
    let refused = extra.refused();
    let mut extra = extra;
    let merge_notice = extra.merge_notice.take();
    let Loc {
        owner,
        name,
        number,
        path,
        want,
    } = *loc;
    let mut header = match repo_header::load(ctx, viewer, owner, name, "issues", path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let actor = viewer.actor();
    let reference = IssueRef::new(header.repo_ref(), number);
    let issue = match issues::get_issue(ctx, actor, reference.clone()).await {
        Ok(issue) => issue,
        Err(error) => return repo_header::failure(&error, path),
    };
    let is_pull = issue.kind == issues::IssueKind::PullRequest;
    // The two URLs lead to each other: a pull request is an issue, but its page is `/pulls/{n}`.
    match (want, is_pull) {
        (Want::Issue, true) => {
            return Redirect::to(&same_page(&header, "pulls", number, path)).into_response();
        }
        (Want::Pull, false) => {
            return Redirect::to(&same_page(&header, "issues", number, path)).into_response();
        }
        _ => {}
    }
    if is_pull {
        header.active = "pulls";
    }
    // A visit reads the notification of the issue (E13.7); the counter in the header below follows.
    let subscription = if viewer.is_signed_in() {
        let _ = notifications::mark_thread_read(ctx, actor, issue.id).await;
        notifications::get_thread_subscription(ctx, actor, issue.repository, issue.id, number)
            .await
            .ok()
    } else {
        None
    };
    let request = |cursor: Option<&str>| match cursor.and_then(|c| c.parse::<cove_core::Cursor>().ok()) {
        Some(cursor) if !cursor.as_str().is_empty() => PageRequest::after(cursor).with_limit(TIMELINE_PAGE),
        _ => PageRequest::first().with_limit(TIMELINE_PAGE),
    };
    let mut timeline = issues::list_timeline(ctx, actor, reference.clone(), request(cursor.as_deref())).await;
    let mut cursor = cursor;
    if matches!(timeline, Err(Error::Invalid { .. })) {
        cursor = None;
        timeline = issues::list_timeline(ctx, actor, reference.clone(), request(None)).await;
    }
    let timeline = match timeline {
        Ok(page) => page,
        Err(error) => return repo_header::failure(&error, path),
    };
    let issue_labels = issues::list_issue_labels(ctx, actor, reference.clone())
        .await
        .unwrap_or_default();
    let milestone = issues::issue_milestone(ctx, actor, reference.clone())
        .await
        .ok()
        .flatten();
    let assignees = issues::list_assignees(ctx, actor, reference.clone())
        .await
        .unwrap_or_default();
    let participants = issues::list_participants(ctx, actor, reference.clone())
        .await
        .unwrap_or_default();
    let all_labels = issues::list_labels(
        ctx,
        actor,
        header.repo_ref(),
        PageRequest::first().with_limit(OPTIONS_MAX),
    )
    .await
    .map(|page| page.items)
    .unwrap_or_default();
    let colors: BTreeMap<i64, String> = all_labels
        .iter()
        .map(|label| (label.id.get(), label.color.clone()))
        .collect();

    let signed_in = viewer.is_signed_in();
    let me = viewer.user_id();
    let writable = signed_in && !header.archived;
    let is_author = issue.author.as_ref().is_some_and(|a| Some(a.id) == me);
    let can_organize = writable && header.can_write;
    let can_triage = writable && (header.can_write || is_author);

    // The Markdown of the body and of the comments, rendered through the cache, then linked.
    let body_rendered = markup::render(Some(&format!("issue-body:{}", issue.id.get())), &issue.body);
    let comment_rendered: Vec<_> = timeline
        .items
        .iter()
        .filter_map(|entry| match &entry.event {
            TimelineEvent::Comment { body, .. } => Some((
                entry.id,
                markup::render(Some(&format!("comment:{}", entry.id.get())), body),
            )),
            _ => None,
        })
        .collect();
    let review_texts = if is_pull {
        pull_page::review_texts(&timeline.items)
    } else {
        pull_page::ReviewTexts::default()
    };
    let mut htmls: Vec<&str> = vec![body_rendered.html()];
    htmls.extend(comment_rendered.iter().map(|(_, r)| r.html()));
    htmls.extend(review_texts.htmls());
    let targets: Targets = markup::resolve(ctx, actor, &header.repo_ref(), Some(number), &htmls).await;
    let linked = |html: &str| markup::link(html, &targets, &header.owner, &header.name);
    let mut review_cards = pull_page::review_cards(&timeline.items, &review_texts, &linked, &header, number);

    let comment_ids: Vec<CommentId> = comment_rendered.iter().map(|(id, _)| *id).collect();
    let base = header.path(&format!("/issues/{number}"));
    // A locked conversation is open to collaborators only (E10.16).
    let can_comment = writable && (!issue.locked || header.can_write);
    let (issue_reactions, mut comment_reactions) =
        issue_extras::bars(ctx, actor, &reference, &base, &comment_ids, can_comment).await;
    let entries: Vec<EntryView> = timeline
        .items
        .iter()
        .filter_map(|entry| {
            let id = entry.id.get();
            if let TimelineEvent::Comment { body, edited_at, .. } = &entry.event {
                let position = comment_ids.iter().position(|cid| *cid == entry.id)?;
                let reactions =
                    std::mem::replace(&mut comment_reactions[position], issue_extras::empty_bar());
                let (ago, title) = when(entry.created_at);
                let html = comment_rendered
                    .iter()
                    .find(|(cid, _)| *cid == entry.id)
                    .map(|(_, r)| linked(r.html()))
                    .unwrap_or_default();
                let mine = entry.actor.as_ref().is_some_and(|a| Some(a.id) == me);
                let (author, avatar) = entry.actor.as_ref().map_or_else(
                    || (i18n::t("issues.ghost").into_owned(), "/-/avatar/ghost".to_owned()),
                    |user| (user.name.clone(), format!("/-/avatar/{}", user.name)),
                );
                let base = header.path(&format!("/issues/{number}/comments/{id}"));
                Some(EntryView {
                    anchor: format!("comment-{id}"),
                    comment: Some(CommentView {
                        edit_id: format!("edit-{id}"),
                        author,
                        avatar,
                        when: ago,
                        when_title: title,
                        edited: edited_at.map(|t| when(t).0),
                        history_url: header.path(&format!("/issues/{number}/history?comment={id}")),
                        html,
                        raw: body.clone(),
                        can_edit: writable && (header.can_write || mine),
                        edit_action: format!("{base}/edit"),
                        delete_url: format!("{base}/delete"),
                        reactions,
                    }),
                    event: None,
                    review: None,
                })
            } else if let Some(card) = review_cards.remove(&id) {
                Some(EntryView {
                    anchor: format!("review-{id}"),
                    comment: None,
                    event: None,
                    review: Some(card),
                })
            } else {
                event_view(entry, &colors, &header).map(|event| EntryView {
                    anchor: format!("event-{id}"),
                    comment: None,
                    event: Some(event),
                    review: None,
                })
            }
        })
        .collect();

    // The sidebar's options, for those who may change them.
    let label_opts: Vec<LabelOption> = if can_organize {
        all_labels
            .iter()
            .map(|label| LabelOption {
                checked: issue_labels
                    .iter()
                    .any(|c| c.origin == label.origin && c.id == label.id),
                class: label_css::class(&label.color),
                value: label_value(label),
                org: label.origin == issues::LabelOrigin::Organization,
                name: label.name.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let milestone_opts = if can_organize {
        let current = milestone.as_ref().map_or("", |m| m.title.as_str());
        let mut options: Vec<MilestoneOption> = issues::list_milestones(
            ctx,
            actor,
            header.repo_ref(),
            Some(IssueState::Open),
            PageRequest::first().with_limit(OPTIONS_MAX),
        )
        .await
        .map(|page| page.items)
        .unwrap_or_default()
        .into_iter()
        .map(|m| MilestoneOption {
            selected: m.title.eq_ignore_ascii_case(current),
            title: m.title,
        })
        .collect();
        // A closed milestone the issue is in stays selectable.
        if !current.is_empty() && !options.iter().any(|o| o.selected) {
            options.push(MilestoneOption {
                selected: true,
                title: current.to_owned(),
            });
        }
        options
    } else {
        Vec::new()
    };
    let css = label_css::stylesheet(
        all_labels
            .iter()
            .map(|l| l.color.as_str())
            .chain(issue_labels.iter().map(|l| l.color.as_str())),
    );
    let base = header.path(&format!("/issues/{number}"));
    let planning = super::issue_planning::sidebar(ctx, viewer, &header, &reference, can_organize).await;
    let pull = if is_pull {
        pull_page::load(ctx, viewer, &header, &issue, can_triage, merge_notice).await
    } else {
        None
    };
    let open = issue.state == IssueState::Open;
    let author_name = issue
        .author
        .as_ref()
        .map_or_else(|| i18n::t("issues.ghost").into_owned(), |u| u.name.clone());
    let meta = i18n::tf2(
        "issues.meta_opened",
        "when",
        &when(issue.created_at).0,
        "who",
        &author_name,
    );
    let state_reason = issue.state_reason.filter(|_| !open).map(|reason| {
        i18n::t(match reason {
            StateReason::Completed => "issue.reason_completed",
            StateReason::NotPlanned => "issue.reason_not_planned",
            StateReason::Duplicate => "issue.reason_duplicate",
        })
        .into_owned()
    });
    let shell = Shell::new(ctx, viewer, path, "").await;
    let page = ShowPage {
        subscribe: subscription.as_ref().map(subscribe_view),
        sign_in_url: shell.sign_in_url.clone(),
        shell,
        css,
        number,
        page_title: i18n::tf2(
            "issue.title",
            "title",
            &issue.title,
            "number",
            &number.to_string(),
        ),
        title: issue.title.clone(),
        open,
        state_label: i18n::t(if open { "issues.open" } else { "issues.closed" }).into_owned(),
        state_reason,
        meta,
        author: issue.author.as_ref().map(Person::of),
        body_html: linked(body_rendered.html()),
        body_edited: issue.edited_at.map(|t| when(t).0),
        body_history_url: header.path(&format!("/issues/{number}/history")),
        issue_reactions,
        pinned: issue.pin_position.is_some(),
        locked: issue.locked,
        lock_note: issue.locked.then(|| match issue.lock_reason {
            Some(reason) => i18n::tf(
                "issue.locked_because",
                "reason",
                &issue_extras::reason_label(reason),
            ),
            None => i18n::t("issue.locked").into_owned(),
        }),
        lock_reasons: issue_extras::reason_options(issue.lock_reason),
        can_comment,
        due: issue_extras::due_view(issue.due_at, issue.is_overdue(ctx.now())),
        entries,
        next_url: timeline
            .next_cursor
            .map(|c| format!("{base}?cursor={}#timeline", urlencode(c.as_str()))),
        first_url: cursor.map(|_| base.clone()),
        signed_in,
        can_triage,
        can_organize,
        labels: issue_labels
            .iter()
            .map(|label| Chip {
                name: label.name.clone(),
                class: label_css::class(&label.color),
            })
            .collect(),
        label_opts,
        milestone: milestone.as_ref().map(|m| MilestoneLink {
            title: m.title.clone(),
            url: header.path(&format!("/milestones/{}", m.id.get())),
        }),
        milestone_opts,
        assignees: assignees.iter().map(Person::of).collect(),
        participants: participants.iter().map(Person::of).collect(),
        comment_draft: extra.comment_draft,
        comment_error: extra.comment_error,
        general_error: extra.general_error,
        repo_path: format!("{}/{}", header.owner, header.name),
        planning,
        pull,
        base,
        repo: header,
    };
    let mut response = render(&page);
    if refused {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
    }
    response
}

fn urlencode(text: &str) -> String {
    serde_urlencoded::to_string([("", text)])
        .unwrap_or_default()
        .trim_start_matches('=')
        .to_owned()
}

async fn show(
    state: State<Ctx>,
    viewer: Viewer,
    path: Path<(String, String, String)>,
    raw: RawQuery,
    uri: OriginalUri,
) -> Response {
    show_kind(state, viewer, path, raw, uri, Want::Issue).await
}

async fn show_pull(
    state: State<Ctx>,
    viewer: Viewer,
    path: Path<(String, String, String)>,
    raw: RawQuery,
    uri: OriginalUri,
) -> Response {
    show_kind(state, viewer, path, raw, uri, Want::Pull).await
}

async fn show_kind(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, String)>,
    RawQuery(raw): RawQuery,
    OriginalUri(uri): OriginalUri,
    want: Want,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let cursor = raw
        .as_deref()
        .and_then(|raw| serde_urlencoded::from_str::<Vec<(String, String)>>(raw).ok())
        .and_then(|pairs| pairs.into_iter().find(|(k, _)| k == "cursor").map(|(_, v)| v));
    build(
        &ctx,
        &viewer,
        &Loc::new(&owner, &name, number, &path).wanting(want),
        cursor,
        Extra::default(),
    )
    .await
}

// ---------------------------------------------------------------------------------------------------
// Forms

/// The fields of a posted form (`_csrf` is the session layer's), repeated ones kept in order.
pub(crate) struct Form(Vec<(String, String)>);

impl Form {
    pub(crate) fn parse(body: &Bytes) -> Option<Form> {
        if body.len() > MAX_BODY_BYTES {
            return None;
        }
        serde_urlencoded::from_bytes(body).ok().map(Form)
    }

    pub(crate) fn get(&self, key: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, v)| v.as_str())
    }

    pub(crate) fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> {
        self.0
            .iter()
            .filter(move |(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// What every form handler starts with: the number, the parsed form, the page's path.
macro_rules! prepare {
    ($number:expr, $body:expr, $owner:expr, $name:expr) => {{
        let Some(number) = parse_number(&$number) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Some(form) = Form::parse(&$body) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        (number, form, format!("/{}/{}/issues/{}", $owner, $name, number))
    }};
}

/// After a form: the issue page (or an anchor on it) when it worked, the page with the refusal when not.
pub(crate) async fn finish(
    ctx: &Ctx,
    user: &SignedInUser,
    loc: &Loc<'_>,
    result: Result<Option<String>, Error>,
    draft: Option<String>,
) -> Response {
    let path = loc.path;
    match result {
        Ok(anchor) => {
            let fragment = anchor.map(|a| format!("#{a}")).unwrap_or_default();
            Redirect::to(&format!("{path}{fragment}")).into_response()
        }
        Err(Error::NotFound) => StatusCode::NOT_FOUND.into_response(),
        Err(Error::Forbidden) => StatusCode::FORBIDDEN.into_response(),
        Err(Error::Unauthenticated) => Redirect::to(&super::shell::sign_in_url(path)).into_response(),
        Err(error) => {
            let locale = crate::i18n::current();
            let errors = FormErrors::from_error(locale, &error, "body");
            let text = errors
                .get("body")
                .or(errors.get("title"))
                .cloned()
                .or(errors.general.clone())
                .unwrap_or_else(|| i18n::error_message(locale, &error));
            let extra = match draft {
                Some(draft) => Extra {
                    comment_draft: draft,
                    comment_error: Some(text),
                    general_error: None,
                    merge_notice: None,
                },
                None => Extra {
                    general_error: Some(text),
                    ..Extra::default()
                },
            };
            build(ctx, user.viewer(), loc, None, extra).await
        }
    }
}

async fn comment(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let text = form.get("body").to_owned();
    let action = form.get("action");
    // "Close with comment" and "Reopen with comment": a blank text only changes the state.
    let wants_state = matches!(action, "close" | "reopen");
    let mut anchor = None;
    let mut result: Result<(), Error> = Ok(());
    if !(wants_state && text.trim().is_empty()) {
        match issues::create_comment(
            &ctx,
            user.actor(),
            CreateComment {
                issue: reference.clone(),
                body: text.clone(),
            },
        )
        .await
        {
            Ok(created) => {
                super::attachments::attach_from_form(
                    &ctx,
                    user.actor(),
                    reference.clone(),
                    Some(created.id),
                    form.get("attachments"),
                )
                .await;
                anchor = Some(format!("comment-{}", created.id.get()));
            }
            Err(error) => result = Err(error),
        }
    }
    if result.is_ok() && wants_state {
        let changed = set_state(
            &ctx,
            user.actor(),
            reference,
            action == "close",
            form.get("reason"),
        )
        .await;
        if let Err(error) = changed {
            result = Err(error);
        }
    }
    finish(
        &ctx,
        &user,
        &Loc::new(&owner, &name, number, &path),
        result.map(|()| anchor),
        Some(text),
    )
    .await
}

/// Closes or reopens an issue or a pull request: a pull request goes through its own services, which refuse
/// what an issue would allow (closing a merged one, reopening one whose branches are gone).
async fn set_state(
    ctx: &Ctx,
    actor: &cove_core::Actor,
    reference: IssueRef,
    close: bool,
    reason: &str,
) -> Result<(), Error> {
    let pull = if close {
        pulls::close_pull_request(ctx, actor, reference.clone())
            .await
            .map(|_| ())
    } else {
        pulls::reopen_pull_request(ctx, actor, reference.clone())
            .await
            .map(|_| ())
    };
    match pull {
        // Not a pull request (or not visible: the issue service says so as well).
        Err(Error::NotFound) => {
            if close {
                issues::close_issue(ctx, actor, reference, reason_of(reason))
                    .await
                    .map(|_| ())
            } else {
                issues::reopen_issue(ctx, actor, reference).await.map(|_| ())
            }
        }
        other => other,
    }
}

fn reason_of(value: &str) -> StateReason {
    match value {
        "not_planned" => StateReason::NotPlanned,
        "duplicate" => StateReason::Duplicate,
        _ => StateReason::Completed,
    }
}

async fn title(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let result = issues::update_issue(
        &ctx,
        user.actor(),
        UpdateIssue {
            issue: reference,
            title: Some(form.get("title").trim().to_owned()),
            body: None,
        },
    )
    .await
    .map(|_| None);
    finish(&ctx, &user, &Loc::new(&owner, &name, number, &path), result, None).await
}

async fn state(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let result = set_state(
        &ctx,
        user.actor(),
        reference,
        form.get("action") != "reopen",
        form.get("reason"),
    )
    .await
    .map(|()| None);
    finish(&ctx, &user, &Loc::new(&owner, &name, number, &path), result, None).await
}

/// The form value of a label in the sidebar: `r<id>` for the repository's, `o<id>` for the
/// organization's (their ids are in different number spaces).
fn label_value(label: &issues::Label) -> String {
    let prefix = match label.origin {
        issues::LabelOrigin::Repository => 'r',
        issues::LabelOrigin::Organization => 'o',
    };
    format!("{prefix}{}", label.id.get())
}

/// The label a form value of [`label_value`] names; any other text is a label name (a hand-written
/// form).
fn label_from_value(value: &str) -> LabelRef {
    let by_id = value
        .get(1..)
        .and_then(|digits| digits.parse::<i64>().ok())
        .zip(value.as_bytes().first());
    match by_id {
        Some((id, b'r')) => LabelRef::Id(cove_core::LabelId::new(id)),
        Some((id, b'o')) => LabelRef::Organization {
            organization_label: cove_core::LabelId::new(id),
        },
        _ => LabelRef::Name(value.to_owned()),
    }
}

async fn labels(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let wanted: Vec<(String, LabelRef)> = form
        .all("label")
        .map(|value| (value.to_owned(), label_from_value(value)))
        .collect();
    let result = async {
        let current = issues::list_issue_labels(&ctx, user.actor(), reference.clone()).await?;
        // Add first: an exclusive label takes its siblings off by itself.
        for (value, label) in &wanted {
            if !current
                .iter()
                .any(|c| label_value(c) == *value || c.name.eq_ignore_ascii_case(value))
            {
                issues::add_issue_label(&ctx, user.actor(), reference.clone(), label.clone()).await?;
            }
        }
        let now = issues::list_issue_labels(&ctx, user.actor(), reference.clone()).await?;
        for label in now {
            let value = label_value(&label);
            if !wanted
                .iter()
                .any(|(w, _)| *w == value || w.eq_ignore_ascii_case(&label.name))
            {
                let by_id = match label.origin {
                    issues::LabelOrigin::Repository => LabelRef::Id(label.id),
                    issues::LabelOrigin::Organization => LabelRef::Organization {
                        organization_label: label.id,
                    },
                };
                issues::remove_issue_label(&ctx, user.actor(), reference.clone(), by_id).await?;
            }
        }
        Ok(Some("sidebar".to_owned()))
    }
    .await;
    finish(&ctx, &user, &Loc::new(&owner, &name, number, &path), result, None).await
}

async fn milestone(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let title = form.get("milestone").trim();
    let target = (!title.is_empty()).then(|| MilestoneRef::Title(title.to_owned()));
    let result = issues::set_issue_milestone(&ctx, user.actor(), reference, target)
        .await
        .map(|_| Some("sidebar".to_owned()));
    finish(&ctx, &user, &Loc::new(&owner, &name, number, &path), result, None).await
}

async fn assignees(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let change = AssigneeChange {
        issue: reference,
        user: UserRef::Name(form.get("user").trim().to_owned()),
    };
    let result = if form.get("action") == "remove" {
        issues::remove_assignee(&ctx, user.actor(), change).await
    } else {
        issues::add_assignee(&ctx, user.actor(), change).await
    }
    .map(|_| Some("sidebar".to_owned()));
    finish(&ctx, &user, &Loc::new(&owner, &name, number, &path), result, None).await
}

async fn edit_comment(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number, id)): Path<(String, String, String, i64)>,
    body: Bytes,
) -> Response {
    let (number, form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let result = issues::edit_comment(
        &ctx,
        user.actor(),
        EditComment {
            issue: reference,
            comment: CommentId::new(id),
            body: form.get("body").to_owned(),
        },
    )
    .await
    .map(|_| Some(format!("comment-{id}")));
    finish(&ctx, &user, &Loc::new(&owner, &name, number, &path), result, None).await
}

#[derive(Template)]
#[template(path = "pages/issues/confirm.html")]
struct ConfirmPage {
    shell: Shell,
    repo: RepoHeader,
    css: Option<String>,
    heading: String,
    text: String,
    chip: Option<Chip>,
    action: String,
    cancel_url: String,
}

async fn delete_page(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number, id)): Path<(String, String, String, i64)>,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = format!("/{owner}/{name}/issues/{number}/comments/{id}/delete");
    let header = match repo_header::load(&ctx, user.viewer(), &owner, &name, "issues", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    let cancel_url = header.path(&format!("/issues/{number}#comment-{id}"));
    render(&ConfirmPage {
        shell: Shell::new(&ctx, user.viewer(), &path, "").await,
        css: None,
        heading: i18n::t("issue.delete_heading").into_owned(),
        text: i18n::t("issue.delete_text").into_owned(),
        chip: None,
        action: path,
        cancel_url,
        repo: header,
    })
}

async fn delete_comment(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number, id)): Path<(String, String, String, i64)>,
    body: Bytes,
) -> Response {
    let (number, _form, path) = prepare!(number, body, owner, name);
    let reference = IssueRef::new(
        cove_core::repos::RepoRef::name(owner.clone(), name.clone()),
        number,
    );
    let result = issues::delete_comment(&ctx, user.actor(), reference, CommentId::new(id))
        .await
        .map(|()| None);
    finish(&ctx, &user, &Loc::new(&owner, &name, number, &path), result, None).await
}
