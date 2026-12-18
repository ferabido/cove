//! The pull request pages (E11.23, E11.24): `/{owner}/{repo}/pulls/{number}` (the conversation), `/commits`
//! and `/files`, and the merge box.
//!
//! A pull request is an issue, so the conversation is the issue page (`issue_page.rs`) with what a pull request
//! adds: the header with the branches and the three tabs ([`HeadView`], macro `pulls/macros.html`), the review
//! cards in the timeline ([`ReviewCard`]), the merge box ([`MergeBox`]) and the sidebar of reviewers
//! (`pull_review.rs`). `/issues/{n}` of a pull request redirects here and `/pulls/{n}` of an issue redirects to
//! its page; both keep the query.
//!
//! # The page follows the head (E11.23)
//!
//! The header carries `#pull-live` with the URL of `GET /{owner}/{repo}/pulls/{n}/-/state` and the tag of the
//! state the page was built from (head and base tips, state, draft flag, mergeability, last change of the
//! conversation). With script, `js/pull.js` asks that URL every 20 seconds with `If-None-Match`; the answer is 304
//! while nothing changed and 200 with another tag when it did, then the script shows `#pull-changed`, a link that
//! swaps the page's live parts (`#pull-main`). Without script `#pull-live` holds a link that reloads the page.
//! The endpoint costs a few reads and no git work. A push, a force push, a merge or a new comment of somebody
//! else changes the tag.
//!
//! # The merge box (E11.24)
//!
//! [`MergeBox`] is built from what the services say: the pull request (state, draft flag, mergeability), the
//! repository's merge settings (allowed styles and the default), the review summary and the viewer's rights.
//! Blockers are facts that make a merge impossible right now (`closed`, `merged`, `draft`, `head_deleted`,
//! `checking`, `conflicts`, `unrelated`, `already_merged`, `archived`); each shows as `.blocker[data-code]`
//! and hides the merge forms. **Gates** (`.gate`) are what a repository may require before merging:
//! the review decision is shown (approvals, requested changes, requests) but not enforced, because the service
//! does not enforce it yet. The protection rules of the base branch (M17) add their blockers
//! ([`PullRequest::blockers`]: `merge_restricted`, `approvals_required`, `changes_requested`,
//! `status_missing`, `status_failed`, `status_pending`, `not_up_to_date`) to the same list; the merge forms stay
//! hidden while one stands (an administrator overrides through MCP, see `docs/dev/protection.md`). Every allowed style has a form of its own (no script needed): title and message
//! for `merge` and `squash`, a box for deleting the head branch, the tips the page looked at
//! (`expected_head`, `expected_base`) so a push between looking and clicking is refused (`head_changed`,
//! `branch_changed`). A head that is behind the base offers the update buttons (merge, rebase); conflicts of a
//! merge or an update come back as `#merge-notice` with the files.
//!
//! Who may do what is decided by the services; the page hides controls (`can_write` of the repository header,
//! the author).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use askama::Template;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use cove_auth_web::{SignedInUser, Viewer};
use cove_core::code::Commit;
use cove_core::issues::{Issue, IssueRef, TimelineEntry, TimelineEvent};
use cove_core::pulls::{
    self, MergeOutcome, MergePullRequest, MergeSettings, MergeStyle, Mergeability, PullRequest, PullState,
    ReviewDecision, ReviewState, ReviewSummary, UpdateBranch, UpdateMethod, UpdateOutcome,
};
use cove_core::repos::RepoRef;
use cove_core::{Ctx, PageRequest};
use serde::Deserialize;

use super::issue_page::{Extra, Form, Loc, Want, build, finish, parse_number, short, when};
use super::markup;
use super::repo_header::{self, RepoHeader};
use super::shell::Shell;
use crate::i18n;
use crate::render;

/// Commits on a page of the commits tab.
const COMMITS_PAGE: u32 = 30;
/// The most reviewers named in a gate's text.
const GATE_NAMES: usize = 3;

pub(crate) fn routes() -> Router<Ctx> {
    Router::new()
        .route("/{owner}/{repo}/pulls/{number}/commits", get(commits_tab))
        .route("/{owner}/{repo}/pulls/{number}/-/state", get(live_state))
        .route("/{owner}/{repo}/pulls/{number}/merge", post(merge))
        .route(
            "/{owner}/{repo}/pulls/{number}/update-branch",
            post(update_branch),
        )
        .route(
            "/{owner}/{repo}/pulls/{number}/delete-branch",
            post(delete_branch),
        )
        .route("/{owner}/{repo}/pulls/{number}/draft", post(draft))
        .route("/{owner}/{repo}/pulls/{number}/revert", post(revert))
        .route(
            "/{owner}/{repo}/pulls/{number}/maintainer-edits",
            post(maintainer_edits),
        )
        .route(
            "/{owner}/{repo}/pulls/{number}/conflicts",
            get(conflicts_page).post(resolve_conflicts),
        )
        .route("/{owner}/{repo}/pulls/{number}/auto-merge", post(auto_merge))
        .route(
            "/{owner}/{repo}/pulls/{number}/auto-merge/cancel",
            post(cancel_auto_merge),
        )
}

// ---------------------------------------------------------------------------------------------------
// The header with the tabs

/// Which tab a pull request page is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    Conversation,
    Commits,
    Files,
}

impl Tab {
    fn name(self) -> &'static str {
        match self {
            Tab::Conversation => "conversation",
            Tab::Commits => "commits",
            Tab::Files => "files",
        }
    }
}

/// What `pulls/macros.html` shows above every pull request page: title, state, the branches and the tabs.
pub(crate) struct HeadView {
    pub(crate) number: i64,
    pub(crate) title: String,
    /// `open`, `draft`, `merged` or `closed`.
    pub(crate) state: &'static str,
    pub(crate) state_label: String,
    pub(crate) state_icon: &'static str,
    pub(crate) state_class: &'static str,
    pub(crate) head_branch: String,
    /// The tree of the head branch; none while the branch does not exist.
    pub(crate) head_url: Option<String>,
    pub(crate) base_branch: String,
    pub(crate) base_url: String,
    pub(crate) meta: String,
    pub(crate) tab: &'static str,
    pub(crate) conversation_url: String,
    pub(crate) commits_url: String,
    pub(crate) files_url: String,
    pub(crate) comments: i64,
    /// The URL the script polls, and the tag of the state this page shows.
    pub(crate) poll_url: String,
    pub(crate) etag: String,
    /// The page without query: what the reload link leads to.
    pub(crate) page_url: String,
    pub(crate) can_edit_title: bool,
    pub(crate) title_action: String,
}

/// The tag of the state a page was built from.
fn live_tag(pull: &PullRequest) -> String {
    let mut hasher = DefaultHasher::new();
    pull.head_commit.hash(&mut hasher);
    pull.base_commit.hash(&mut hasher);
    format!("{:?}", pull.pull_state).hash(&mut hasher);
    pull.draft.hash(&mut hasher);
    pull.head_deleted.hash(&mut hasher);
    format!("{:?}", pull.mergeability).hash(&mut hasher);
    pull.issue.updated_at.as_unix_millis().hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

pub(crate) fn head_view(header: &RepoHeader, pull: &PullRequest, tab: Tab, can_edit_title: bool) -> HeadView {
    let number = pull.issue.number;
    let (state, label, icon, class) = match (pull.pull_state, pull.draft) {
        (PullState::Merged, _) => ("merged", "pulls.state_merged", "git-merge", "badge-done"),
        (PullState::Closed, _) => ("closed", "pulls.state_closed", "git-pull-request", "badge-danger"),
        (PullState::Open, true) => ("draft", "pulls.state_draft", "git-pull-request", ""),
        (PullState::Open, false) => ("open", "pulls.state_open", "git-pull-request", "badge-success"),
    };
    let author = pull
        .issue
        .author
        .as_ref()
        .map_or_else(|| i18n::t("issues.ghost").into_owned(), |u| u.name.clone());
    let base = header.path(&format!("/pulls/{number}"));
    HeadView {
        number,
        title: pull.issue.title.clone(),
        state,
        state_label: i18n::t(label).into_owned(),
        state_icon: icon,
        state_class: class,
        head_url: match &pull.head_repository {
            // Another repository: its branch page, unless the fork is gone.
            Some(from) if from.deleted => None,
            Some(from) => Some(format!(
                "/{}/src/branch/{}",
                from.full_name,
                crate::code_pages::enc_path(&pull.head_branch)
            )),
            // An AGit pull request has no branch to link to.
            None => (!pull.head_deleted && pull.flow == cove_core::pulls::PullFlow::Branch).then(|| {
                header.path(&format!(
                    "/src/branch/{}",
                    crate::code_pages::enc_path(&pull.head_branch)
                ))
            }),
        },
        head_branch: match &pull.head_repository {
            Some(from) => format!("{}:{}", from.full_name, pull.head_branch),
            None => pull.head_branch.clone(),
        },
        base_url: header.path(&format!(
            "/src/branch/{}",
            crate::code_pages::enc_path(&pull.base_branch)
        )),
        base_branch: pull.base_branch.clone(),
        meta: i18n::tf2(
            "issues.meta_opened",
            "when",
            &when(pull.issue.created_at).0,
            "who",
            &author,
        ),
        tab: tab.name(),
        conversation_url: base.clone(),
        commits_url: format!("{base}/commits"),
        files_url: format!("{base}/files"),
        comments: i64::try_from(pull.issue.comment_count).unwrap_or(0),
        poll_url: format!("{base}/-/state"),
        etag: live_tag(pull),
        page_url: base.clone(),
        can_edit_title,
        title_action: format!("{}/title", header.path(&format!("/issues/{number}"))),
    }
}

// ---------------------------------------------------------------------------------------------------
// The conversation page: what it adds to the issue page

/// What the issue page shows of a pull request.
pub(crate) struct PullPage {
    pub(crate) head: HeadView,
    pub(crate) merge: MergeBox,
    pub(crate) reviews: Option<super::pull_review::ReviewSidebar>,
}

/// Loads what the conversation page adds (called by `issue_page::build` for a pull request); `None` when the
/// pull request cannot be read (the page then shows the issue part only, which it cannot happen for: the issue
/// was just read).
pub(crate) async fn load(
    ctx: &Ctx,
    viewer: &Viewer,
    header: &RepoHeader,
    issue: &Issue,
    can_triage: bool,
    notice: Option<MergeNotice>,
) -> Option<PullPage> {
    let actor = viewer.actor();
    let reference = IssueRef::new(header.repo_ref(), issue.number);
    let pull = pulls::get_pull_request(ctx, actor, reference.clone())
        .await
        .ok()?;
    let summary = pulls::get_review_summary(ctx, actor, reference).await.ok();
    let settings = pulls::get_merge_settings(ctx, actor, header.repo_ref())
        .await
        .ok();
    // A finished pull request keeps its stored head state, so ask for the branch itself.
    let branch_exists = if pull.pull_state != PullState::Open
        && header.can_write
        && !header.archived
        && !pull.head_is_elsewhere()
    {
        let list = cove_core::code::list_branches(
            ctx,
            actor,
            cove_core::code::ListBranches {
                repo: header.repo_ref(),
                query: Some(pull.head_branch.clone()),
                divergence: false,
                page: PageRequest::first().with_limit(50),
            },
        )
        .await;
        list.is_ok_and(|l| l.items.iter().any(|b| b.name == pull.head_branch))
    } else {
        false
    };
    let merge = merge_box(
        header,
        &pull,
        branch_exists,
        summary.as_ref(),
        settings.as_ref(),
        &MergeRights {
            can_merge: header.can_write && !header.archived,
            can_triage,
        },
        notice,
    );
    let reviews = super::pull_review::sidebar(header, &pull, summary.as_ref(), header.can_write);
    Some(PullPage {
        head: head_view(header, &pull, Tab::Conversation, can_triage),
        merge,
        reviews,
    })
}

// ---------------------------------------------------------------------------------------------------
// Reviews in the timeline

/// The Markdown texts of the reviews and inline comments of a page, rendered once and linked with the rest.
#[derive(Default)]
pub(crate) struct ReviewTexts {
    items: Vec<(String, Arc<cove_markup::Rendered>)>,
}

impl ReviewTexts {
    pub(crate) fn htmls(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|(_, r)| r.html())
    }

    fn get(&self, key: &str) -> Option<&cove_markup::Rendered> {
        self.items.iter().find(|(k, _)| k == key).map(|(_, r)| &**r)
    }
}

fn comment_key(id: i64) -> String {
    format!("rc:{id}")
}

pub(crate) fn review_texts(entries: &[TimelineEntry]) -> ReviewTexts {
    let mut items = Vec::new();
    for entry in entries {
        match &entry.event {
            TimelineEvent::ReviewSubmitted { body, threads, .. } => {
                let key = format!("review:{}", entry.id.get());
                items.push((key.clone(), markup::render(Some(&key), body)));
                for thread in threads {
                    for comment in &thread.comments {
                        let key = comment_key(comment.id.get());
                        items.push((key.clone(), markup::render(Some(&key), &comment.body)));
                    }
                }
            }
            TimelineEvent::ReviewReply { thread: Some(thread) } => {
                for comment in &thread.comments {
                    let key = comment_key(comment.id.get());
                    items.push((key.clone(), markup::render(Some(&key), &comment.body)));
                }
            }
            _ => {}
        }
    }
    ReviewTexts { items }
}

/// A line of the code a thread is about.
pub(crate) struct CodeLine {
    pub(crate) n: u32,
    pub(crate) text: String,
}

/// A comment of a thread.
pub(crate) struct ThreadComment {
    pub(crate) author: String,
    pub(crate) avatar: String,
    pub(crate) when: String,
    pub(crate) when_title: String,
    pub(crate) html: String,
}

/// A thread as the timeline shows it.
pub(crate) struct ThreadCard {
    pub(crate) path: String,
    pub(crate) lines: String,
    pub(crate) outdated: bool,
    pub(crate) resolved: bool,
    pub(crate) code: Vec<CodeLine>,
    pub(crate) comments: Vec<ThreadComment>,
    pub(crate) url: String,
}

/// A submitted review or a reply on a thread, as a card of the timeline.
pub(crate) struct ReviewCard {
    pub(crate) author: String,
    pub(crate) avatar: String,
    pub(crate) when: String,
    pub(crate) when_title: String,
    /// `approved`, `changes_requested`, `commented` or `reply`.
    pub(crate) state: &'static str,
    pub(crate) icon: &'static str,
    pub(crate) verb: String,
    pub(crate) html: String,
    pub(crate) dismissed: bool,
    pub(crate) threads: Vec<ThreadCard>,
}

fn thread_card(
    thread: &pulls::TimelineThread,
    texts: &ReviewTexts,
    linked: &dyn Fn(&str) -> String,
    header: &RepoHeader,
    number: i64,
) -> ThreadCard {
    let (first, last) = (thread.start_line, thread.line);
    let lines = if first == last || first == 0 {
        i18n::tf("pulls.thread_line", "n", &last.to_string())
    } else {
        i18n::tf2(
            "pulls.thread_lines",
            "from",
            &first.to_string(),
            "to",
            &last.to_string(),
        )
    };
    ThreadCard {
        path: thread.path.clone(),
        lines,
        outdated: thread.outdated,
        resolved: thread.resolved,
        code: thread
            .code
            .lines
            .iter()
            .enumerate()
            .map(|(i, text)| CodeLine {
                n: thread.code.first_line + u32::try_from(i).unwrap_or(0),
                text: text.clone(),
            })
            .collect(),
        comments: thread
            .comments
            .iter()
            .map(|c| {
                let (ago, title) = when(c.created_at);
                let (author, avatar) = c.author.as_ref().map_or_else(
                    || (i18n::t("issues.ghost").into_owned(), "/-/avatar/ghost".to_owned()),
                    |u| (u.name.clone(), format!("/-/avatar/{}", u.name)),
                );
                ThreadComment {
                    author,
                    avatar,
                    when: ago,
                    when_title: title,
                    html: texts
                        .get(&comment_key(c.id.get()))
                        .map(|r| linked(r.html()))
                        .unwrap_or_default(),
                }
            })
            .collect(),
        url: header.path(&format!("/pulls/{number}/files#thread-{}", thread.thread.get())),
    }
}

/// The cards of the review entries of a page, by timeline id.
pub(crate) fn review_cards(
    entries: &[TimelineEntry],
    texts: &ReviewTexts,
    linked: &dyn Fn(&str) -> String,
    header: &RepoHeader,
    number: i64,
) -> HashMap<i64, ReviewCard> {
    let mut cards = HashMap::new();
    for entry in entries {
        let (ago, title) = when(entry.created_at);
        let (author, avatar) = entry.actor.as_ref().map_or_else(
            || (i18n::t("issues.ghost").into_owned(), "/-/avatar/ghost".to_owned()),
            |u| (u.name.clone(), format!("/-/avatar/{}", u.name)),
        );
        let card = match &entry.event {
            TimelineEvent::ReviewSubmitted {
                state,
                dismissed,
                threads,
                ..
            } => {
                let (kind, icon, verb) = match state {
                    ReviewState::Approved => ("approved", "circle-check", "pulls.review_approved"),
                    ReviewState::ChangesRequested => {
                        ("changes_requested", "circle-alert", "pulls.review_changes")
                    }
                    _ => ("commented", "message-square", "pulls.review_commented"),
                };
                ReviewCard {
                    author,
                    avatar,
                    when: ago,
                    when_title: title,
                    state: kind,
                    icon,
                    verb: i18n::t(verb).into_owned(),
                    html: texts
                        .get(&format!("review:{}", entry.id.get()))
                        .map(|r| linked(r.html()))
                        .unwrap_or_default(),
                    dismissed: *dismissed,
                    threads: threads
                        .iter()
                        .map(|t| thread_card(t, texts, linked, header, number))
                        .collect(),
                }
            }
            TimelineEvent::ReviewReply { thread: Some(thread) } => ReviewCard {
                author,
                avatar,
                when: ago,
                when_title: title,
                state: "reply",
                icon: "message-square",
                verb: i18n::t("pulls.review_reply").into_owned(),
                html: String::new(),
                dismissed: false,
                threads: vec![thread_card(thread, texts, linked, header, number)],
            },
            _ => continue,
        };
        cards.insert(entry.id.get(), card);
    }
    cards
}

/// The label of a merge style as the timeline names it (`manual` for a merge done outside).
pub(crate) fn style_label(style: &str) -> String {
    match style {
        "merge" => i18n::t("pulls.style_merge").into_owned(),
        "squash" => i18n::t("pulls.style_squash").into_owned(),
        "rebase" => i18n::t("pulls.style_rebase").into_owned(),
        "fast_forward_only" => i18n::t("pulls.style_fast_forward").into_owned(),
        _ => i18n::t("pulls.style_manual").into_owned(),
    }
}

// ---------------------------------------------------------------------------------------------------
// The merge box

/// What the viewer may do, as far as the page knows.
pub(crate) struct MergeRights {
    /// Writes the repository and it is not archived: may merge and update the branch.
    pub(crate) can_merge: bool,
    /// The author or a writer: may change the draft state.
    pub(crate) can_triage: bool,
}

/// A fact that makes merging impossible now.
pub(crate) struct Blocker {
    /// `closed`, `merged`, `draft`, `head_deleted`, `checking`, `conflicts`, `unrelated`, `already_merged`,
    /// `archived`.
    pub(crate) code: &'static str,
    pub(crate) text: String,
}

/// A requirement the repository may place on a merge, with where it stands. Today the review decision (shown,
/// not enforced); M16 adds `checks`, M17 turns gates into blockers.
pub(crate) struct Gate {
    /// `reviews` or (M16) `checks`.
    pub(crate) kind: &'static str,
    /// `ok`, `pending`, `failed` or `info`.
    pub(crate) state: &'static str,
    pub(crate) text: String,
}

/// The form of one merge style.
pub(crate) struct StyleForm {
    pub(crate) value: &'static str,
    pub(crate) label: String,
    pub(crate) hint: String,
    pub(crate) open: bool,
    /// The style takes a title and a message (`merge`, `squash`).
    pub(crate) has_message: bool,
    pub(crate) title: String,
}

/// The update buttons: the head is behind the base.
pub(crate) struct UpdateView {
    pub(crate) action: String,
}

/// A refused merge or update: what to say and the conflicting files.
pub(crate) struct MergeNotice {
    pub(crate) text: String,
    pub(crate) files: Vec<String>,
    pub(crate) total: i64,
}

/// The merge box of the conversation page.
pub(crate) struct MergeBox {
    /// `merged`, `closed`, `blocked`, `ready`.
    pub(crate) status: &'static str,
    pub(crate) base: String,
    pub(crate) blockers: Vec<Blocker>,
    pub(crate) gates: Vec<Gate>,
    pub(crate) styles: Vec<StyleForm>,
    pub(crate) update: Option<UpdateView>,
    pub(crate) merged: Option<String>,
    pub(crate) merge_commit: Option<(String, String)>,
    /// The head branch that can be deleted now (a finished pull request whose branch exists).
    pub(crate) delete_branch: Option<String>,
    pub(crate) expected_head: String,
    pub(crate) expected_base: String,
    pub(crate) notice: Option<MergeNotice>,
    pub(crate) conflicts: Vec<String>,
    /// May turn a draft into a pull request ready for review, or the other way round.
    pub(crate) can_draft: bool,
    pub(crate) draft: bool,
    pub(crate) head_branch: String,
    pub(crate) base_branch: String,
    /// Merge when ready (E11.28): the viewer may schedule the merge.
    pub(crate) can_auto_merge: bool,
    /// The schedule, when the pull request has one.
    pub(crate) auto_merge: Option<AutoMergeNote>,
    /// The viewer may resolve the conflicts in the browser (E11.35): a writer, a pull request inside one repository.
    pub(crate) can_resolve: bool,
    /// For an open pull request from a fork the viewer may switch maintainer edits of: the current state
    /// (E11.32).
    pub(crate) maintainer_toggle: Option<bool>,
    /// The viewer may revert the merged pull request (E11.31).
    pub(crate) can_revert: bool,
    /// The styles the schedule form offers: the value and the label; the default comes first.
    pub(crate) auto_styles: Vec<(&'static str, String)>,
}

/// What the merge box says about a schedule.
pub(crate) struct AutoMergeNote {
    pub(crate) text: String,
    pub(crate) waiting: Option<String>,
}

fn style_title(style: MergeStyle, pull: &PullRequest) -> String {
    let (title, number) = (pull.issue.title.trim(), pull.issue.number);
    match style {
        MergeStyle::Squash => format!("{title} (#{number})"),
        _ => format!(
            "Merge pull request '{title}' (#{number}) from {} into {}",
            pull.head_branch, pull.base_branch
        ),
    }
}

fn style_form(style: MergeStyle, default: MergeStyle, pull: &PullRequest) -> StyleForm {
    let (label, hint) = match style {
        MergeStyle::Merge => ("pulls.style_merge", "pulls.style_merge_hint"),
        MergeStyle::Squash => ("pulls.style_squash", "pulls.style_squash_hint"),
        MergeStyle::Rebase => ("pulls.style_rebase", "pulls.style_rebase_hint"),
        MergeStyle::FastForwardOnly => ("pulls.style_fast_forward", "pulls.style_fast_forward_hint"),
    };
    StyleForm {
        value: style.as_str(),
        label: i18n::t(label).into_owned(),
        hint: i18n::t(hint).into_owned(),
        open: style == default,
        has_message: matches!(style, MergeStyle::Merge | MergeStyle::Squash),
        title: style_title(style, pull),
    }
}

fn names(list: &[String]) -> String {
    let mut shown: Vec<&str> = list.iter().take(GATE_NAMES).map(String::as_str).collect();
    let more = list.len().saturating_sub(GATE_NAMES);
    let mut text = shown.join(", ");
    if more > 0 {
        text.push_str(&format!(" +{more}"));
    }
    shown.clear();
    text
}

/// The gate of the review decision.
fn review_gate(summary: &ReviewSummary) -> Gate {
    let who = |wanted: pulls::ReviewerState| -> Vec<String> {
        summary
            .reviewers
            .iter()
            .filter(|r| r.state == wanted)
            .filter_map(|r| r.reviewer.as_ref().map(|u| u.name.clone()))
            .collect()
    };
    let (state, text) = match summary.decision {
        ReviewDecision::ChangesRequested => (
            "failed",
            i18n::tf(
                "pulls.gate_changes",
                "who",
                &names(&who(pulls::ReviewerState::ChangesRequested)),
            ),
        ),
        ReviewDecision::Approved => (
            "ok",
            i18n::tn("pulls.gate_approved", i64::from(summary.approvals)),
        ),
        ReviewDecision::ReviewRequired if !summary.requested.is_empty() => (
            "pending",
            i18n::tn(
                "pulls.gate_requested",
                i64::try_from(summary.requested.len()).unwrap_or(0),
            ),
        ),
        ReviewDecision::ReviewRequired => ("info", i18n::t("pulls.gate_none").into_owned()),
    };
    Gate {
        kind: "reviews",
        state,
        text,
    }
}

/// A blocker the protection rules of the base branch name.
fn protection_blocker(found: &pulls::MergeBlocker) -> Blocker {
    use pulls::MergeBlocker as B;
    let text = match found {
        B::MergeRestricted => i18n::t("pulls.blocker_merge_restricted").into_owned(),
        B::ApprovalsRequired { have, need } => i18n::tf2(
            "pulls.blocker_approvals_required",
            "need",
            &need.to_string(),
            "have",
            &have.to_string(),
        ),
        B::ChangesRequested { .. } => i18n::t("pulls.blocker_changes_requested").into_owned(),
        B::StatusMissing { context } => i18n::tf("pulls.blocker_status_missing", "context", context),
        B::StatusFailed { context, .. } => i18n::tf("pulls.blocker_status_failed", "context", context),
        B::StatusPending { context, .. } => i18n::tf("pulls.blocker_status_pending", "context", context),
        B::NotUpToDate => i18n::t("pulls.blocker_not_up_to_date").into_owned(),
        B::CodeOwnerReviewRequired { owners, .. } => {
            i18n::tf("pulls.blocker_code_owners", "owners", &owners.join(", "))
        }
        _ => i18n::t("pulls.blocker_merge_restricted").into_owned(),
    };
    Blocker {
        code: found.code(),
        text,
    }
}

/// Builds the merge box (see the module documentation for the rules).
pub(crate) fn merge_box(
    header: &RepoHeader,
    pull: &PullRequest,
    branch_exists: bool,
    summary: Option<&ReviewSummary>,
    settings: Option<&MergeSettings>,
    rights: &MergeRights,
    notice: Option<MergeNotice>,
) -> MergeBox {
    let number = pull.issue.number;
    let base = header.path(&format!("/pulls/{number}"));
    let blocker = |code: &'static str| Blocker {
        code,
        text: i18n::t(match code {
            "closed" => "pulls.blocker_closed",
            "merged" => "pulls.blocker_merged",
            "draft" => "pulls.blocker_draft",
            "head_deleted" => "pulls.blocker_head_deleted",
            "checking" => "pulls.blocker_checking",
            "conflicts" => "pulls.blocker_conflicts",
            "unrelated" => "pulls.blocker_unrelated",
            "already_merged" => "pulls.blocker_already_merged",
            _ => "pulls.blocker_archived",
        })
        .into_owned(),
    };
    let mut blockers = Vec::new();
    let mut conflicts = Vec::new();
    let open = pull.pull_state == PullState::Open;
    if open {
        if header.archived {
            blockers.push(blocker("archived"));
        }
        if pull.draft {
            blockers.push(blocker("draft"));
        }
        // The protection rules of the base branch (E11.16 to E11.18).
        for found in &pull.blockers {
            blockers.push(protection_blocker(found));
        }
        match &pull.mergeability {
            Mergeability::Checking => blockers.push(blocker("checking")),
            Mergeability::Conflict { files, .. } => {
                blockers.push(blocker("conflicts"));
                conflicts.clone_from(files);
            }
            Mergeability::AlreadyMerged => blockers.push(blocker("already_merged")),
            Mergeability::Unrelated => blockers.push(blocker("unrelated")),
            Mergeability::Unavailable => blockers.push(blocker("head_deleted")),
            _ => {}
        }
    }
    let status = match pull.pull_state {
        PullState::Merged => "merged",
        PullState::Closed => "closed",
        PullState::Open if blockers.is_empty() => "ready",
        PullState::Open => "blocked",
    };
    let mut styles = Vec::new();
    if status == "ready" && rights.can_merge {
        let default = settings.map_or(MergeStyle::Merge, |s| s.default_style);
        let allowed: Vec<MergeStyle> =
            settings.map_or_else(|| MergeStyle::ALL.to_vec(), |s| s.allowed.clone());
        styles = allowed
            .into_iter()
            .map(|s| style_form(s, default, pull))
            .collect();
    }
    let behind = open
        && !pull.head_deleted
        && pull
            .merge_base
            .as_deref()
            .is_some_and(|mb| mb != pull.base_commit)
        && rights.can_merge;
    let finished_branch =
        (!open && branch_exists && rights.can_merge && pull.head_branch != header.default_branch)
            .then(|| pull.head_branch.clone());
    let (merged, merge_commit) = match (pull.pull_state, &pull.merged_at, &pull.merge_commit) {
        (PullState::Merged, Some(at), commit) => (
            Some(when(*at).0),
            commit
                .as_ref()
                .map(|c| (short(c).to_owned(), header.path(&format!("/commit/{c}")))),
        ),
        _ => (None, None),
    };
    MergeBox {
        status,
        base,
        blockers,
        gates: summary.map(review_gate).into_iter().collect(),
        styles,
        update: behind.then(|| UpdateView {
            action: header.path(&format!("/pulls/{number}/update-branch")),
        }),
        merged,
        merge_commit,
        delete_branch: finished_branch,
        expected_head: pull.head_commit.clone(),
        expected_base: pull.base_commit.clone(),
        notice,
        conflicts,
        can_draft: open && rights.can_triage && !header.archived,
        draft: pull.draft,
        head_branch: pull.head_branch.clone(),
        base_branch: pull.base_branch.clone(),
        can_auto_merge: open
            && rights.can_merge
            && !pull.head_deleted
            && !matches!(
                pull.mergeability,
                Mergeability::Conflict { .. } | Mergeability::Unrelated | Mergeability::Unavailable
            ),
        auto_merge: pull.auto_merge.as_ref().map(auto_merge_note),
        can_resolve: open && rights.can_merge && !pull.head_is_elsewhere(),
        maintainer_toggle: (open && rights.can_triage && pull.head_repository.is_some())
            .then_some(pull.allow_maintainer_edits),
        can_revert: pull.pull_state == PullState::Merged && rights.can_merge && !header.archived,
        auto_styles: {
            let default = settings.map_or(MergeStyle::Merge, |s| s.default_style);
            let mut allowed: Vec<MergeStyle> =
                settings.map_or_else(|| MergeStyle::ALL.to_vec(), |s| s.allowed.clone());
            allowed.sort_by_key(|s| *s != default);
            allowed
                .into_iter()
                .map(|s| (s.as_str(), i18n::t(style_label_key(s)).into_owned()))
                .collect()
        },
    }
}

fn style_label_key(style: MergeStyle) -> &'static str {
    match style {
        MergeStyle::Merge => "pulls.style_merge",
        MergeStyle::Squash => "pulls.style_squash",
        MergeStyle::Rebase => "pulls.style_rebase",
        MergeStyle::FastForwardOnly => "pulls.style_fast_forward",
    }
}

/// The text of a schedule and of what it waits for.
fn auto_merge_note(auto: &pulls::AutoMerge) -> AutoMergeNote {
    let who = auto.scheduled_by.clone().unwrap_or_default();
    let waiting = auto.blocker.as_deref().map(|code| {
        let key = match code {
            "approvals_required" => "pulls.auto_waiting_approvals",
            "changes_requested" => "pulls.auto_waiting_changes",
            "status_missing" | "status_pending" | "status_failed" => "pulls.auto_waiting_checks",
            "not_up_to_date" => "pulls.auto_waiting_up_to_date",
            "merge_restricted" => "pulls.auto_waiting_restricted",
            "draft" => "pulls.auto_waiting_draft",
            _ => "pulls.auto_waiting_other",
        };
        i18n::t(key).into_owned()
    });
    AutoMergeNote {
        text: i18n::tf("pulls.auto_scheduled", "who", &who),
        waiting,
    }
}

// ---------------------------------------------------------------------------------------------------
// Forms

fn path_of(owner: &str, name: &str, number: i64) -> String {
    format!("/{owner}/{name}/pulls/{number}")
}

fn pull_ref(owner: &str, name: &str, number: i64) -> IssueRef {
    IssueRef::new(RepoRef::name(owner, name), number)
}

fn nonblank(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_owned())
}

/// Shows the page again with a refusal that has files (conflicts).
async fn refuse(
    ctx: &Ctx,
    user: &SignedInUser,
    loc: &Loc<'_>,
    text: String,
    files: Vec<String>,
    total: u64,
) -> Response {
    build(
        ctx,
        user.viewer(),
        loc,
        None,
        Extra {
            merge_notice: Some(MergeNotice {
                text,
                files,
                total: i64::try_from(total).unwrap_or(i64::MAX),
            }),
            ..Extra::default()
        },
    )
    .await
}

async fn merge(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let Some(style) = MergeStyle::ALL
        .into_iter()
        .find(|s| s.as_str() == form.get("style"))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let message_style = matches!(style, MergeStyle::Merge | MergeStyle::Squash);
    let result = pulls::merge_pull_request(
        &ctx,
        user.actor(),
        MergePullRequest {
            pull: pull_ref(&owner, &name, number),
            style: Some(style),
            title: nonblank(form.get("title")).filter(|_| message_style),
            message: nonblank(form.get("message")).filter(|_| message_style),
            delete_branch: form.get("delete_branch") == "1",
            expected_head: nonblank(form.get("expected_head")),
            expected_base: nonblank(form.get("expected_base")),
            override_protection: form.get("override_protection") == "1",
        },
    )
    .await;
    match result {
        Ok(MergeOutcome::Conflicts { files, total }) => {
            let text = i18n::t("pulls.merge_conflicts").into_owned();
            refuse(&ctx, &user, &loc, text, files, total).await
        }
        Ok(_) => finish(&ctx, &user, &loc, Ok(Some("merge-box".to_owned())), None).await,
        Err(error) => finish(&ctx, &user, &loc, Err(error), None).await,
    }
}

async fn maintainer_edits(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let result = pulls::set_maintainer_edits(
        &ctx,
        user.actor(),
        pull_ref(&owner, &name, number),
        form.get("allow") == "1",
    )
    .await;
    finish(
        &ctx,
        &user,
        &loc,
        result.map(|_| Some("merge-box".to_owned())),
        None,
    )
    .await
}

async fn revert(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(_form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let result = pulls::revert_pull_request(
        &ctx,
        user.actor(),
        pulls::RevertPullRequest {
            pull: pull_ref(&owner, &name, number),
            onto: None,
            new_branch: None,
        },
    )
    .await;
    match result {
        Ok(pulls::PickOutcome::Picked(done)) => match done.pull_request {
            Some(pull) => {
                Redirect::to(&format!("/{owner}/{name}/pulls/{}", pull.issue.number)).into_response()
            }
            None => Redirect::to(&format!("/{owner}/{name}/src/branch/{}", done.branch)).into_response(),
        },
        Ok(pulls::PickOutcome::Conflicts { files, total }) => {
            let text = i18n::t("pulls.revert_conflicts").into_owned();
            refuse(&ctx, &user, &loc, text, files, total).await
        }
        Ok(_) => finish(&ctx, &user, &loc, Ok(None), None).await,
        Err(error) => finish(&ctx, &user, &loc, Err(error), None).await,
    }
}

async fn auto_merge(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let style = match form.get("style") {
        "" => None,
        other => match MergeStyle::parse(other) {
            Some(style) => Some(style),
            None => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    let result = pulls::schedule_auto_merge(
        &ctx,
        user.actor(),
        pulls::ScheduleAutoMerge {
            pull: pull_ref(&owner, &name, number),
            style,
            title: None,
            message: None,
            delete_branch: form.get("delete_branch") == "1",
            keep_on_push: form.get("keep_on_push") == "1",
        },
    )
    .await;
    finish(
        &ctx,
        &user,
        &loc,
        result.map(|_| Some("merge-box".to_owned())),
        None,
    )
    .await
}

async fn cancel_auto_merge(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(_form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let result = pulls::cancel_auto_merge(&ctx, user.actor(), pull_ref(&owner, &name, number)).await;
    finish(
        &ctx,
        &user,
        &loc,
        result.map(|_| Some("merge-box".to_owned())),
        None,
    )
    .await
}

async fn update_branch(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let method = match form.get("method") {
        "rebase" => UpdateMethod::Rebase,
        "merge" => UpdateMethod::Merge,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let result = pulls::try_update_branch(
        &ctx,
        user.actor(),
        UpdateBranch {
            pull: pull_ref(&owner, &name, number),
            method,
            expected_head: nonblank(form.get("expected_head")),
        },
    )
    .await;
    match result {
        Ok(UpdateOutcome::Conflicts { files, total }) => {
            let text = i18n::t("pulls.update_conflicts").into_owned();
            refuse(&ctx, &user, &loc, text, files, total).await
        }
        Ok(_) => finish(&ctx, &user, &loc, Ok(Some("merge-box".to_owned())), None).await,
        Err(error) => finish(&ctx, &user, &loc, Err(error), None).await,
    }
}

async fn delete_branch(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(_form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let pull = match pulls::get_pull_request(&ctx, user.actor(), pull_ref(&owner, &name, number)).await {
        Ok(pull) => pull,
        Err(error) => return finish(&ctx, &user, &loc, Err(error), None).await,
    };
    // Only the branch of a finished pull request: an open one still needs it.
    if pull.pull_state == PullState::Open {
        return finish(
            &ctx,
            &user,
            &loc,
            Err(cove_core::Error::conflict(pulls::codes::NOT_OPEN)),
            None,
        )
        .await;
    }
    let result = cove_core::code_write::delete_branch(
        &ctx,
        user.actor(),
        cove_core::code_write::DeleteBranch {
            repo: RepoRef::name(owner.clone(), name.clone()),
            name: pull.head_branch,
            expected_tip: Some(pull.head_commit),
        },
    )
    .await
    .map(|_| Some("merge-box".to_owned()));
    finish(&ctx, &user, &loc, result, None).await
}

async fn draft(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let to_draft = match form.get("action") {
        "draft" => true,
        "ready" => false,
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    let result = pulls::update_pull_request(
        &ctx,
        user.actor(),
        pulls::UpdatePullRequest {
            pull: pull_ref(&owner, &name, number),
            title: None,
            body: None,
            draft: Some(to_draft),
            base: None,
        },
    )
    .await
    .map(|_| Some("merge-box".to_owned()));
    finish(&ctx, &user, &loc, result, None).await
}

// ---------------------------------------------------------------------------------------------------
// The live endpoint

/// `GET /{owner}/{repo}/pulls/{n}/-/state`: the tag of the page's state (no git work). `304` for the tag the
/// script holds.
async fn live_state(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = path_of(&owner, &name, number);
    let pull = match pulls::get_pull_request(&ctx, viewer.actor(), pull_ref(&owner, &name, number)).await {
        Ok(pull) => pull,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let tag = live_tag(&pull);
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == tag));
    let mut response = if matches {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            tag.clone(),
        )
            .into_response()
    };
    let headers = response.headers_mut();
    if let Ok(value) = tag.parse() {
        headers.insert(header::ETAG, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-cache"),
    );
    response
}

// ---------------------------------------------------------------------------------------------------
// The commits tab

struct CommitRow {
    short: String,
    url: String,
    summary: String,
    author: String,
    when: String,
    when_title: String,
}

#[derive(Template)]
#[template(path = "pages/pulls/commits.html")]
struct CommitsPage {
    shell: Shell,
    repo: RepoHeader,
    head: HeadView,
    title: String,
    commits: Vec<CommitRow>,
    next_url: Option<String>,
    first_url: Option<String>,
}

#[derive(Default, Deserialize)]
struct CommitsQuery {
    #[serde(default)]
    cursor: String,
}

fn commit_row(header: &RepoHeader, c: &Commit) -> CommitRow {
    CommitRow {
        short: short(&c.id).to_owned(),
        url: header.path(&format!("/commit/{}", c.id)),
        summary: c.summary.clone(),
        author: c.author.name.clone(),
        when: c.committer.time.map(i18n::ago).unwrap_or_default(),
        when_title: c.committer.time.map(i18n::datetime).unwrap_or_default(),
    }
}

async fn commits_tab(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, String)>,
    Query(query): Query<CommitsQuery>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let mut header = match repo_header::load(&ctx, &viewer, &owner, &name, "pulls", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    header.active = "pulls";
    let reference = pull_ref(&owner, &name, number);
    let pull = match pulls::get_pull_request(&ctx, viewer.actor(), reference.clone()).await {
        Ok(pull) => pull,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let cursor = query
        .cursor
        .parse::<cove_core::Cursor>()
        .ok()
        .filter(|c| !c.as_str().is_empty());
    let page = match &cursor {
        Some(cursor) => PageRequest::after(cursor.clone()),
        None => PageRequest::first(),
    }
    .with_limit(COMMITS_PAGE);
    let list = pulls::list_pull_commits(
        &ctx,
        viewer.actor(),
        pulls::ListPullCommits {
            pull: reference,
            with_total: false,
            page,
        },
    )
    .await;
    let list = match list {
        Ok(list) => list,
        // A cursor of an older head: start again.
        Err(cove_core::Error::Invalid { .. }) if cursor.is_some() => {
            return Redirect::to(&header.path(&format!("/pulls/{number}/commits"))).into_response();
        }
        Err(error) => return repo_header::failure(&error, &path),
    };
    let base = header.path(&format!("/pulls/{number}/commits"));
    let shell = Shell::new(&ctx, &viewer, &path, "").await;
    let can_edit = viewer.is_signed_in()
        && !header.archived
        && (header.can_write
            || pull
                .issue
                .author
                .as_ref()
                .is_some_and(|a| Some(a.id) == viewer.user_id()));
    render(&CommitsPage {
        title: i18n::tf2(
            "issue.title",
            "title",
            &pull.issue.title,
            "number",
            &number.to_string(),
        ),
        head: head_view(&header, &pull, Tab::Commits, can_edit),
        commits: list
            .commits
            .items
            .iter()
            .map(|c| commit_row(&header, c))
            .collect(),
        next_url: list.commits.next_cursor.as_ref().map(|c| {
            format!(
                "{base}?{}",
                serde_urlencoded::to_string([("cursor", c.as_str())]).unwrap_or_default()
            )
        }),
        first_url: cursor.map(|_| base),
        shell,
        repo: header,
    })
}

// ---------------------------------------------------------------------------------------------------
// Resolving conflicts (E11.35)

/// One conflicted file of the resolver.
struct ConflictView {
    path: String,
    binary: bool,
    head_deleted: bool,
    base_deleted: bool,
    /// What the text box starts with: the merge's attempt with conflict markers.
    edit: String,
}

#[derive(Template)]
#[template(path = "pages/pulls/conflicts.html")]
struct ConflictsPage {
    shell: Shell,
    repo: RepoHeader,
    head: HeadView,
    title: String,
    action: String,
    /// The head tip the page is about.
    head_tip: String,
    files: Vec<ConflictView>,
    /// Why there is nothing to resolve (a code), or the reason the page cannot be used.
    note: Option<String>,
}

async fn conflicts_page(
    State(ctx): State<Ctx>,
    viewer: Viewer,
    Path((owner, name, number)): Path<(String, String, String)>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let Some(number) = parse_number(&number) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = uri.path_and_query().map_or("/", |p| p.as_str()).to_owned();
    let mut header = match repo_header::load(&ctx, &viewer, &owner, &name, "pulls", &path).await {
        Ok(header) => header,
        Err(response) => return response,
    };
    header.active = "pulls";
    if !header.can_write || header.archived {
        return StatusCode::FORBIDDEN.into_response();
    }
    let reference = pull_ref(&owner, &name, number);
    let pull = match pulls::get_pull_request(&ctx, viewer.actor(), reference.clone()).await {
        Ok(pull) => pull,
        Err(error) => return repo_header::failure(&error, &path),
    };
    let (files, head_tip, note) = match pulls::get_merge_conflicts(&ctx, viewer.actor(), reference).await {
        Ok(found) => (
            found
                .files
                .into_iter()
                .map(|f| ConflictView {
                    edit: f.merged.clone().or_else(|| f.head.clone()).unwrap_or_default(),
                    path: f.path,
                    binary: f.binary,
                    head_deleted: f.head_deleted,
                    base_deleted: f.base_deleted,
                })
                .collect(),
            found.head,
            None,
        ),
        Err(error @ cove_core::Error::Conflict { .. }) => (
            Vec::new(),
            String::new(),
            Some(i18n::error_message(i18n::current(), &error)),
        ),
        Err(error) => return repo_header::failure(&error, &path),
    };
    let shell = Shell::new(&ctx, &viewer, &path, "").await;
    render(&ConflictsPage {
        title: i18n::tf2(
            "issue.title",
            "title",
            &pull.issue.title,
            "number",
            &number.to_string(),
        ),
        head: head_view(&header, &pull, Tab::Conversation, false),
        action: header.path(&format!("/pulls/{number}/conflicts")),
        head_tip,
        files,
        note,
        shell,
        repo: header,
    })
}

async fn resolve_conflicts(
    State(ctx): State<Ctx>,
    user: SignedInUser,
    Path((owner, name, number)): Path<(String, String, String)>,
    body: Bytes,
) -> Response {
    let (Some(number), Some(form)) = (parse_number(&number), Form::parse(&body)) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path_of(&owner, &name, number);
    let loc = Loc::new(&owner, &name, number, &path).wanting(Want::Pull);
    let count = form.get("count").parse::<usize>().unwrap_or(0).min(1_000);
    let mut files = Vec::new();
    for i in 0..count {
        let choice = match form.get(&format!("choice_{i}")) {
            "head" => pulls::ResolutionChoice::Head,
            "base" => pulls::ResolutionChoice::Base,
            _ => pulls::ResolutionChoice::Content,
        };
        files.push(pulls::FileResolution {
            path: form.get(&format!("path_{i}")).to_owned(),
            choice,
            // A browser sends the text area with CRLF line breaks.
            content: Some(form.get(&format!("content_{i}")).replace("\r\n", "\n")),
        });
    }
    let head = form.get("head").to_owned();
    let result = pulls::resolve_conflicts(
        &ctx,
        user.actor(),
        pulls::ResolveConflicts {
            pull: pull_ref(&owner, &name, number),
            expected_head: (!head.is_empty()).then_some(head),
            files,
            message: None,
        },
    )
    .await;
    finish(
        &ctx,
        &user,
        &loc,
        result.map(|_| Some("merge-box".to_owned())),
        None,
    )
    .await
}
