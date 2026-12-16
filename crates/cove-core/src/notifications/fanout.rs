//! From events to inbox entries: the notification fan-out (E13.2).
//!
//! [`Notifier::subscribe`] registers a **task subscriber** on the event bus (see `events.rs`): it runs on
//! its own task after the commit that caused the event, and the command does not wait for it. For an event
//! about an issue it
//!
//! 1. reads the issue and its repository, and the candidates: the followers of the thread (and those who
//!    muted it) and the repository's watchers (and those who ignore it), at most
//!    [`RECIPIENTS_MAX`](super::RECIPIENTS_MAX) of each, plus the user a mention or an assignment names;
//! 2. asks [`rules::recipients`] who is notified;
//! 3. drops everyone who is not an active user or **may not read the issue now** (the same check the
//!    services use, `repos::access::user_may`), so nobody is notified about what they cannot see;
//! 4. in one short transaction subscribes the actor (author, commenter) and the user a mention or an
//!    assignment names, and makes or updates the inbox entry of every recipient.
//!
//! A repository created or a collaborator added makes the owner or collaborator watch it (level `all`)
//! unless they chose a level. A failure is logged by the bus and never reaches the command.
//!
//! **Idempotent.** An entry is unique per user and thread and an upsert; an event older than the entry, or
//! the same event again, changes nothing and notifies nobody a second time. **Seam for jobs.** [`process`]
//! takes one [`Envelope`] and does all the work, so the durable job queue (M26 background jobs) can call it
//! from a job instead of from the bus without a change here. **Seam for mail.** [`Notifier::add_sink`]
//! registers a function that receives every [`Fanout`] that changed at least one entry: the e-mail
//! delivery hangs there.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use cove_store::Timestamp;
use cove_store::ids::{CommentId, IssueId, RepoId, UserId};
use cove_store::notifications::{self as inbox_store, Notify};
use cove_store::repos::{self as repo_store, RepoRow};
use cove_store::users as user_store;
use cove_store::watching as store;

use super::rules::{self, Cause, Interest, Reason};
use super::{RECIPIENTS_MAX, WatchLevel};
use crate::actor::{Actor, ActorRef};
use crate::ctx::{Ctx, WeakCtx};
use crate::error::Error;
use crate::events::{Envelope, Event, EventBusBuilder, IssueChange, SubscriberResult};
use crate::issues::IssueKind;
use crate::repos::access::{self, Db, Wanted};

/// A user who got (or whose entry got updated by) a notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct NotifiedUser {
    /// The user.
    pub user: UserId,
    /// Why.
    pub reason: Reason,
}

/// The result of fanning one event out: what happened, to which thread, and who was notified. This is what
/// the delivery channels (e-mail, later web push) receive from [`Notifier::add_sink`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Fanout {
    /// The kind of the event (`issue.comment_created`, ...), as in `Event::kind`.
    pub kind: &'static str,
    /// The event as the rules saw it.
    pub cause: Cause,
    /// The repository.
    pub repository: RepoId,
    /// The thread.
    pub issue: IssueId,
    /// Its number in the repository.
    pub number: i64,
    /// An issue or a pull request.
    pub thread: IssueKind,
    /// Who caused the event.
    pub actor: ActorRef,
    /// The comment, for a comment or a mention in one.
    pub comment: Option<CommentId>,
    /// The time of the event.
    pub at: Timestamp,
    /// The users whose inbox entry was made or updated, in user order. Never the actor.
    pub recipients: Vec<NotifiedUser>,
}

type SinkFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A delivery channel hanging on the fan-out; see [`Notifier::add_sink`].
pub type Sink = Arc<dyn Fn(Arc<Fanout>) -> SinkFuture + Send + Sync>;

#[derive(Default)]
struct Inner {
    ctx: OnceLock<WeakCtx>,
    sinks: Mutex<Vec<Sink>>,
}

/// The notification subscriber of an instance: made before the context (the event bus is part of it),
/// registered on the bus with [`subscribe`](Self::subscribe) and bound to the context with
/// [`bind`](Self::bind) once that exists. Cheap to clone.
#[derive(Clone, Default)]
pub struct Notifier {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifier")
            .field("bound", &self.inner.ctx.get().is_some())
            .finish()
    }
}

impl Notifier {
    /// A notifier that is not bound yet; until [`bind`](Self::bind) it ignores events.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the task subscriber `notifications` on `builder`. It is ordered: the fan-out of an event
    /// sees the subscriptions that earlier events made (the author of a new issue follows it before the
    /// first comment is fanned out).
    pub fn subscribe(&self, builder: EventBusBuilder) -> EventBusBuilder {
        let notifier = self.clone();
        builder.ordered_task("notifications", move |envelope| {
            let notifier = notifier.clone();
            async move { notifier.handle(&envelope).await }
        })
    }

    /// Tells the notifier which context to work on (it holds it weakly). Call it once, after building the
    /// context whose bus this notifier was registered on.
    pub fn bind(&self, ctx: &Ctx) {
        let _ = self.inner.ctx.set(ctx.downgrade());
    }

    /// Registers a delivery channel: `sink` is called, on the subscriber's task, with every [`Fanout`] that
    /// notified at least one user. A slow sink delays only the notifications behind it.
    pub fn add_sink<F, Fut>(&self, sink: F)
    where
        F: Fn(Arc<Fanout>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let sink: Sink = Arc::new(move |fanout| Box::pin(sink(fanout)));
        self.inner
            .sinks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(sink);
    }

    async fn handle(&self, envelope: &Envelope) -> SubscriberResult {
        let Some(ctx) = self.inner.ctx.get().and_then(WeakCtx::upgrade) else {
            return Ok(());
        };
        if let Some(fanout) = process(&ctx, envelope).await? {
            let fanout = Arc::new(fanout);
            let sinks: Vec<Sink> = self.inner.sinks.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for sink in sinks {
                sink(Arc::clone(&fanout)).await;
            }
        }
        Ok(())
    }
}

/// The part of an event the rules care about.
fn cause_of(event: &Event) -> Option<(Cause, &IssueChange, Option<CommentId>)> {
    match event {
        Event::IssueOpened(change) => Some((Cause::Opened, change, None)),
        Event::IssueClosed(closed) => Some((Cause::Closed, &closed.issue, None)),
        // A merge ends the thread like a close does (the mail layer of M26 can tell them apart).
        Event::PullRequestMerged(merged) => Some((Cause::Closed, &merged.issue, None)),
        Event::IssueReopened(change) => Some((Cause::Reopened, change, None)),
        Event::IssueCommentCreated(comment) => {
            Some((Cause::Commented, &comment.issue, Some(comment.comment)))
        }
        // Reviews and replies in a review notify like comments; a review request addresses the reviewer
        // like an assignment does.
        Event::PullReviewSubmitted(review) => Some((Cause::Commented, &review.issue, Some(review.entry))),
        Event::PullThreadReplied(reply) => Some((Cause::Commented, &reply.issue, reply.entry)),
        Event::PullReviewRequested(request) => {
            Some((Cause::Assigned { user: request.user }, &request.issue, None))
        }
        Event::IssueAssigned(assigned) => {
            Some((Cause::Assigned { user: assigned.user }, &assigned.issue, None))
        }
        Event::UserMentioned(mention) => Some((
            Cause::Mentioned { user: mention.user },
            &mention.issue,
            mention.comment,
        )),
        _ => None,
    }
}

/// Handles one event: the whole work of the subscriber. Returns what was fanned out when an issue event
/// notified somebody.
///
/// # Errors
/// Only the store's: the caller (the bus) logs it.
pub async fn process(ctx: &Ctx, envelope: &Envelope) -> Result<Option<Fanout>, Error> {
    match &envelope.event {
        Event::RepositoryCreated(created) => {
            auto_watch(ctx, created.repository, created.owner, envelope.at).await?;
            Ok(None)
        }
        Event::CollaboratorAdded(added) => {
            auto_watch(ctx, added.repository, added.user, envelope.at).await?;
            Ok(None)
        }
        // Closing keywords and reference events of the pushed commits (E10.8): a job does the work.
        Event::RepositoryPushed(pushed) => {
            crate::issues::on_commit_push(ctx, envelope.actor.user(), pushed).await;
            Ok(None)
        }
        event => match cause_of(event) {
            Some((cause, change, comment)) => fan_out(ctx, envelope, cause, change, comment).await,
            None => Ok(None),
        },
    }
}

/// The owner of a new repository and a new collaborator watch it, unless they chose a level before. An
/// organization as owner watches nothing (only users have an inbox).
async fn auto_watch(ctx: &Ctx, repo: RepoId, user: UserId, at: Timestamp) -> Result<(), Error> {
    let Some(row) = user_store::get(ctx.store().reader(), user).await? else {
        return Ok(());
    };
    if row.state == "disabled" {
        return Ok(());
    }
    let mut uow = ctx.write(&Actor::System).await?;
    store::watch_unless_chosen(uow.tx(), repo, user, "all", at).await?;
    uow.commit().await?;
    Ok(())
}

/// Whether `user` is an active account that may read the thread's unit of `repo` now.
async fn may_read(ctx: &Ctx, repo: &RepoRow, kind: IssueKind, user: UserId) -> Result<bool, Error> {
    let Some(row) = user_store::get(ctx.store().reader(), user).await? else {
        return Ok(false);
    };
    if row.state == "disabled" {
        return Ok(false);
    }
    access::user_may(
        Db::Reader(ctx.store()),
        repo,
        user,
        row.is_admin,
        Wanted::read(kind.unit()),
    )
    .await
}

async fn fan_out(
    ctx: &Ctx,
    envelope: &Envelope,
    cause: Cause,
    change: &IssueChange,
    comment: Option<CommentId>,
) -> Result<Option<Fanout>, Error> {
    let reader = ctx.store().reader();
    let Some(thread) = inbox_store::thread(reader, change.issue).await? else {
        return Ok(None);
    };
    let Some(repo) = repo_store::get(ctx.store().reader(), thread.repository_id).await? else {
        return Ok(None);
    };
    let kind = IssueKind::from_db(&thread.kind)?;
    let actor_user = envelope.actor.user();

    // The candidates: followers and muters of the thread, watchers and ignorers of the repository, and the
    // user an event names.
    let subscriptions = store::subscriptions_of(ctx.store().reader(), thread.id, RECIPIENTS_MAX).await?;
    let watchers = store::repository_watchers(ctx.store().reader(), repo.id, RECIPIENTS_MAX).await?;
    let capped = subscriptions.len() >= RECIPIENTS_MAX as usize || watchers.len() >= RECIPIENTS_MAX as usize;
    if capped {
        tracing::warn!(issue = %thread.id.get(), "notification audience cut at the recipient limit");
    }
    let mut interests: BTreeMap<UserId, Interest> = BTreeMap::new();
    for row in &subscriptions {
        interests
            .entry(row.user_id)
            .or_insert_with(|| Interest::plain(row.user_id))
            .subscription = Some(row.subscribed);
    }
    for (user, level) in &watchers {
        interests
            .entry(*user)
            .or_insert_with(|| Interest::plain(*user))
            .watch = WatchLevel::from_stored(Some(level))?;
    }
    if let Some(target) = cause.target() {
        interests.entry(target).or_insert_with(|| Interest::plain(target));
    }
    if capped {
        // Beyond the limit a candidate's other choice may be missing: ask for it.
        for interest in interests.values_mut() {
            interest.watch = WatchLevel::from_stored(
                store::watch_level(ctx.store().reader(), repo.id, interest.user)
                    .await?
                    .as_deref(),
            )?;
            interest.subscription = store::subscription(ctx.store().reader(), thread.id, interest.user)
                .await?
                .map(|row| row.subscribed);
        }
    }
    let candidates: Vec<Interest> = interests.into_values().collect();
    let chosen = rules::recipients(cause, actor_user, &candidates);

    // Read access at this moment.
    let mut recipients = Vec::with_capacity(chosen.len());
    for recipient in chosen {
        if may_read(ctx, &repo, kind, recipient.user).await? {
            recipients.push(recipient);
        }
    }

    // Who follows the thread from now on: the actor (author, commenter) and the user a mention or an
    // assignment names (who is a recipient, so may read, and follows even after a mute).
    let follow_actor = match (cause, actor_user) {
        (Cause::Opened, Some(user)) => Some((user, "author")),
        (Cause::Commented, Some(user)) => Some((user, "commenter")),
        _ => None,
    };
    let follow_target = match cause {
        Cause::Mentioned { user } => Some((user, "mentioned")),
        Cause::Assigned { user } => Some((user, "assigned")),
        _ => None,
    }
    .filter(|(user, _)| recipients.iter().any(|r| r.user == *user));

    if recipients.is_empty() && follow_actor.is_none() {
        return Ok(None);
    }
    let mut changed = Vec::with_capacity(recipients.len());
    let mut uow = ctx.write(&Actor::System).await?;
    let now = uow.now();
    if let Some((user, source)) = follow_actor {
        store::subscribe_unless_chosen(uow.tx(), thread.id, user, source, now).await?;
    }
    if let Some((user, source)) = follow_target {
        store::set_subscription(uow.tx(), thread.id, user, true, source, now).await?;
    }
    let kind_name = envelope.event.kind();
    for recipient in &recipients {
        let did = inbox_store::upsert(
            uow.tx(),
            &Notify {
                user: recipient.user,
                repository: repo.id,
                issue: thread.id,
                kind: kind_name,
                reason: recipient.reason.as_str(),
                actor: actor_user,
                comment,
                at: envelope.at,
            },
        )
        .await?;
        if did {
            changed.push(NotifiedUser {
                user: recipient.user,
                reason: recipient.reason,
            });
        }
    }
    uow.commit().await?;
    if changed.is_empty() {
        return Ok(None);
    }
    Ok(Some(Fanout {
        kind: kind_name,
        cause,
        repository: repo.id,
        issue: thread.id,
        number: thread.number,
        thread: kind,
        actor: envelope.actor,
        comment,
        at: envelope.at,
        recipients: changed,
    }))
}
