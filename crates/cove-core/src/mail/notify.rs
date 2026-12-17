//! Notification e-mails (E13.4): the sink on the notification fan-out that turns every notified user into a
//! `mail.send` job, and the structured content of that mail.
//!
//! For one [`Fanout`] ([`deliver`]) it reads the thread, the repository, the actor and the text of the
//! event once, then for every recipient decides whether to mail: the instance sends mail, the recipient's
//! class of notifications is on (`MailPreferences`), the account is active with a deliverable address, and
//! the mail would not repeat a mention mail that is coming anyway (a comment that mentions the user also
//! yields a `mentioned` fan-out; the plain comment mail is skipped for a user who gets mention mail). The
//! job is queued with the unique key `notify:{user}:{thread}:{event}`, so the same event never mails a user
//! twice, whatever retried.
//!
//! Threading: the mail that opens a thread has the `Message-ID` `<cove-t{thread}@{host}>`; every later mail
//! of the thread has its own id, `In-Reply-To` and `References` that root. Mail clients group them. No
//! header holds the address of another user: `To` is the recipient only, the ids hold numbers.

use std::sync::Arc;

use cove_store::Timestamp;
use cove_store::issues as issue_store;
use cove_store::notifications as thread_store;
use cove_store::repos as repo_store;
use cove_store::users as user_store;
use serde::{Deserialize, Serialize};

use super::prefs;
use super::unsubscribe;
use super::{Content, Outgoing, addresses, queue};
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::{IssueKind, extract_mentions};
use crate::notifications::{Cause, Fanout, Notifier, Reason};

/// The longest excerpt of an issue or comment in a mail, in characters.
pub const EXCERPT_MAX_CHARS: usize = 2_000;

/// What happened, for the words of a mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum NotifyEvent {
    /// A new issue or pull request.
    Opened,
    /// A comment.
    Commented,
    /// The recipient was mentioned.
    Mentioned,
    /// The recipient was assigned.
    Assigned,
    /// Closed.
    Closed,
    /// Reopened.
    Reopened,
    /// A review approved the pull request (templates only; triggered when pull requests exist).
    ReviewApproved,
    /// A review asked for changes.
    ReviewChangesRequested,
    /// A review only commented.
    ReviewCommented,
    /// The pull request was merged.
    Merged,
}

impl NotifyEvent {
    /// The event of a fan-out cause.
    pub fn of(cause: Cause) -> Self {
        match cause {
            Cause::Opened => Self::Opened,
            Cause::Commented => Self::Commented,
            Cause::Closed => Self::Closed,
            Cause::Reopened => Self::Reopened,
            Cause::Assigned { .. } => Self::Assigned,
            Cause::Mentioned { .. } => Self::Mentioned,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Opened => "opened",
            Self::Commented => "commented",
            Self::Mentioned => "mentioned",
            Self::Assigned => "assigned",
            Self::Closed => "closed",
            Self::Reopened => "reopened",
            Self::ReviewApproved => "approved",
            Self::ReviewChangesRequested => "changes",
            Self::ReviewCommented => "reviewed",
            Self::Merged => "merged",
        }
    }
}

/// A notification mail, as the job stores it: facts, no words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NotificationMail {
    /// What happened.
    pub event: NotifyEvent,
    /// Why the recipient is told.
    pub reason: Reason,
    /// A pull request, not an issue.
    pub pull_request: bool,
    /// `owner/name`.
    pub repository: String,
    /// The number in the repository.
    pub number: i64,
    /// The title of the thread.
    pub title: String,
    /// The display name (else the name) of who caused it; empty when the server did.
    pub actor: String,
    /// The text of the issue or comment, cut to [`EXCERPT_MAX_CHARS`]; user-written, so always data.
    pub excerpt: Option<String>,
    /// Where to read it (the thread, or the comment).
    pub url: String,
    /// The thread's instance-wide id (names the threading headers).
    pub thread: i64,
    /// Tells this event from the others of the thread (names the `Message-ID`).
    pub event_key: String,
    /// The one-click unsubscribe link of this recipient and thread.
    pub unsubscribe_url: String,
    /// The signed address replies go to (`Reply-To`, E13.8); `None` without incoming mail.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// The page where the recipient chooses which notifications are mailed.
    pub preferences_url: String,
    /// When it happened.
    pub at: Timestamp,
}

/// Registers the mail sink on the notifier. Call once, after the context exists (the sink holds it
/// weakly). It does nothing while `mail.enabled` is off.
pub fn attach(notifier: &Notifier, ctx: &Ctx) {
    let weak = ctx.downgrade();
    notifier.add_sink(move |fanout: Arc<Fanout>| {
        let weak = weak.clone();
        async move {
            let Some(ctx) = weak.upgrade() else { return };
            if let Err(error) = deliver(&ctx, &fanout).await {
                tracing::warn!(%error, kind = fanout.kind, "notification mail not queued");
            }
        }
    });
}

fn excerpt(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out: String = trimmed.chars().take(EXCERPT_MAX_CHARS).collect();
    if trimmed.chars().count() > EXCERPT_MAX_CHARS {
        out.push('\u{2026}');
    }
    Some(out)
}

fn mentions_user(text: &str, name: &str) -> bool {
    extract_mentions(text)
        .iter()
        .any(|mentioned| mentioned.eq_ignore_ascii_case(name))
}

/// Queues the mail of one fan-out; returns how many jobs were queued.
///
/// # Errors
/// Only the store's.
pub async fn deliver(ctx: &Ctx, fanout: &Fanout) -> Result<usize, Error> {
    if !ctx.mail_enabled() || fanout.recipients.is_empty() {
        return Ok(0);
    }
    let reader = ctx.store().reader();
    let Some(thread) = thread_store::thread(reader, fanout.issue).await? else {
        return Ok(0);
    };
    let Some(repo) = repo_store::get(ctx.store().reader(), thread.repository_id).await? else {
        return Ok(0);
    };
    let Some(issue) =
        issue_store::get_by_number(ctx.store().reader(), thread.repository_id, thread.number).await?
    else {
        return Ok(0);
    };
    let pull_request = matches!(IssueKind::from_db(&thread.kind)?, IssueKind::PullRequest);
    let comment_text = match fanout.comment {
        Some(comment) => issue_store::get_entry(ctx.store().reader(), fanout.issue, comment)
            .await?
            .map(|entry| entry.body),
        None => None,
    };
    let actor_name = match fanout.actor.user() {
        Some(user) => user_store::get(ctx.store().reader(), user).await?.map(|row| {
            if row.display_name.is_empty() {
                row.name
            } else {
                row.display_name
            }
        }),
        None => None,
    }
    .unwrap_or_default();

    let event = NotifyEvent::of(fanout.cause);
    // The text the mail quotes: the comment, else (a new thread, a mention in the body) the issue's text.
    let text = match event {
        NotifyEvent::Opened => Some(issue.body.clone()),
        NotifyEvent::Commented => comment_text.clone(),
        NotifyEvent::Mentioned => comment_text.clone().or_else(|| Some(issue.body.clone())),
        _ => None,
    };
    let base = ctx.base_url();
    let thread_path = format!(
        "{}/{}/{}/{}",
        base,
        repo.owner_name,
        repo.name,
        if pull_request { "pulls" } else { "issues" }
    );
    let url = match fanout.comment {
        Some(comment) => format!("{thread_path}/{}#comment-{}", thread.number, comment.get()),
        None => format!("{thread_path}/{}", thread.number),
    };
    let event_key = match fanout.comment {
        Some(comment) => format!("c{}", comment.get()),
        None => format!("{}-{}", event.key(), fanout.at.as_unix_millis()),
    };
    let key = unsubscribe::signing_key(ctx).await?;
    let mut queued = 0;
    for recipient in &fanout.recipients {
        let prefs = prefs::load(ctx, recipient.user).await?;
        if !prefs.wants(recipient.reason) {
            continue;
        }
        let Some(user) = user_store::get(ctx.store().reader(), recipient.user).await? else {
            continue;
        };
        let Some(address) = addresses::deliverable_address(ctx, recipient.user).await? else {
            continue;
        };
        // The mention mail of this event comes on its own: do not also send the plain mail.
        if recipient.reason != Reason::Mentioned
            && matches!(event, NotifyEvent::Opened | NotifyEvent::Commented)
            && prefs.mentions
            && text.as_deref().is_some_and(|t| mentions_user(t, &user.name))
        {
            continue;
        }
        let (language, form) = super::style_of(ctx, recipient.user).await;
        let content = NotificationMail {
            event,
            reason: recipient.reason,
            pull_request,
            repository: format!("{}/{}", repo.owner_name, repo.name),
            number: thread.number,
            title: issue.title.clone(),
            actor: actor_name.clone(),
            excerpt: text.as_deref().and_then(excerpt),
            url: url.clone(),
            thread: fanout.issue.get(),
            event_key: event_key.clone(),
            unsubscribe_url: format!(
                "{base}/unsubscribe?token={}",
                unsubscribe::make_token(&key, recipient.user, fanout.issue)
            ),
            reply_to: super::incoming::reply_address(ctx.mail_policy(), &key, recipient.user, fanout.issue),
            preferences_url: format!("{base}/user/settings/notifications"),
            at: fanout.at,
        };
        let message = Outgoing::new(address, language, Content::Notification(content)).with_form(form);
        let unique = format!(
            "notify:{}:{}:{event_key}",
            recipient.user.get(),
            fanout.issue.get()
        );
        if queue(ctx, &message, Some(unique)).await? {
            queued += 1;
        }
    }
    Ok(queued)
}
