# Notifications: watching, subscriptions and the inbox

Service: `cove_core::notifications` (E13.1, E13.2); tools: the `notifications` toolset (`docs/mcp/tools.md`);
web: the inbox page, the header counter and the watch controls (E13.7, see `docs/dev/web.md`). E-mail
delivery (M26, E13.3 and E13.4) hangs on the fan-out described below. Tables: migrations `0049_watching.sql`
and `0050_notifications.sql`.

## Model

- **Watch level** (per user and repository): `all` (every new issue and every comment, close and reopen),
  `participating` (the default: only what the user takes part in or is addressed by) or `ignoring` (nothing,
  not even mentions and assignments). Only `all` and `ignoring` are stored (`repository_watches`).
  The owner of a new repository (a user, not an organization) and a collaborator that is added start with
  `all`, as in Gitea, unless they chose a level already; it is an ordinary stored choice they can change.
- **Subscription** (per user and thread, `issue_subscriptions`): following (`subscribed = 1`) or muted
  (`0`), with the `source` that made it: `manual`, or automatic `author`, `commenter`, `mentioned`,
  `assigned` (`reviewer` is for pull requests, M13). A thread is an issue or, later, a pull request: both are
  rows of `issues`, so subscriptions and notifications already fit pull requests.
- **Notification** (the inbox, `notifications`): one entry per user and thread. A later event updates it:
  the kind of the latest event, why (`reason`), who caused it (`actor`), the comment, the time; it becomes
  **unread** again. **Pinned** is a flag of its own that survives reading.

## Who is notified (E13.1)

`notifications::rules::decide(cause, actor, interest)` is a pure function. `Cause` is what happened
(`Opened`, `Commented`, `Closed`, `Reopened`, `Assigned { user }`, `Mentioned { user }`), `Interest` what one
candidate chose (their watch level and their subscription: following, muted, none). First match wins:

| # | Rule | Result |
|---|---|---|
| 1 | The candidate caused the event | nobody is notified about their own action |
| 2 | The candidate ignores the repository | no |
| 3 | A mention or assignment that names the candidate | yes (`mentioned`, `assigned`), also when the thread is muted: a direct address overrides a mute |
| 4 | A mention or assignment of somebody else | no |
| 5 | The candidate muted the thread | no |
| 6 | The candidate follows the thread | yes (`subscribed`) |
| 7 | The candidate watches all activity of the repository | yes (`watching`) |
| 8 | otherwise | no |

The table-driven test (`rules.rs`) lists every row. The function reads nothing: whether a candidate **may
read the thread** is decided afterwards, at notification time, by the same access check the services use
(`repos::access::user_may`, unit issues or pull requests, active accounts only). Nobody is ever notified
about what they cannot read, whatever their watch level or subscription says.

Automatic subscription (in the fan-out): the author of an opened issue and the author of a comment follow
the thread, unless they chose otherwise earlier (a muted thread stays muted when its muter comments); a
mentioned and an assigned user follow it **forcibly** (a mention overrides a mute). The thread's events that
notify: issue opened, comment created, closed, reopened, assigned, user mentioned. Edits, labels, milestones
and reactions do not.

## From event to entry (E13.2)

1. A command commits and the event bus delivers the events (`events.rs`). `Notifier::subscribe` registered
   the **task subscriber** `notifications`: it runs on its own task, the command does not wait; a failure
   is logged, never passed on. The events of one commit arrive in order.
2. `fanout::process(ctx, &Envelope)` does everything for one event (the same function a job would call):
   reads the issue and its repository, the thread's subscriptions and the repository's watches (at most
   `RECIPIENTS_MAX` = 1,000 of each), asks `rules::recipients`, drops everyone who may not read the thread
   now, and in one short transaction subscribes the actor and the addressed user and upserts the inbox entry
   of every recipient (`ON CONFLICT (user_id, issue_id)`).
3. **Idempotent**: an event older than the entry, or the same event again (same time, kind, actor and
   comment), changes nothing and notifies nobody twice. `process` returns `None` then.
4. `RepositoryCreated` and `CollaboratorAdded` make the owner or collaborator watch (`all`), unless they
   chose.
5. The result is a `Fanout`: kind, cause, repository, thread, number, actor, comment, time and the
   `recipients` whose entry changed (user and reason). **Delivery channels hook here**:
   `Notifier::add_sink(|fanout: Arc<Fanout>| async { ... })` runs on the subscriber's task after the entries
   are stored. The mail agent reads the event data from the `Fanout`, loads what it needs (issue, comment,
   recipients' addresses and preferences) through the services and sends. Entries are created before sinks
   run, so a sink never mails about something the inbox does not have.
6. Wiring: `ferabido-cove/src/app.rs` makes a `Notifier`, registers it on the bus (`event_bus`) and binds it to
   the context after `Ctx` is built (the context owns the bus, so the notifier holds it weakly,
   `Ctx::downgrade`). Tests: `Fixture::with_notifications()` and `settle()` (`wait_idle`).

**Moving to a job.** `process` is self-contained (it takes an `Envelope`, uses the context and returns the
`Fanout`), so the durable job queue can run it from a job per event; the bus subscriber then only enqueues.
The entry upsert is idempotent for the retries a job brings.

## The inbox services

| Function | Tool | What |
|---|---|---|
| `list_notifications(filter, page)` | `list_notifications` | newest event first; state `unread` (default), `read`, `pinned`, `all`; repository; kind; cursor on `(updated_at, id)` |
| `get_notification_counts(by_repository)` | `get_notification_counts` | unread and pinned counters (one query), the repositories with the most unread (a second) |
| `mark_notifications_read(MarkRead)` | `mark_notifications_read` | ids (at most 100), a repository, or everything up to a time; returns how many changed |
| `mark_issue_read(issue)` | | the entry of one issue; one read query when nothing is unread (the web calls it on a visit) |
| `set_notification_pinned(id, bool)` | `pin_notification`, `unpin_notification` | |
| `set_repository_watch`, `get_repository_watch` | `watch_repository`, `get_watch_status` | |
| `list_watched_repositories(level, page)` | `list_watched_repositories` | the repositories with a stored level the user may still read |
| `set_issue_subscription`, `get_issue_subscription` | `subscribe_issue`, `unsubscribe_issue`, `get_watch_status` | |

Rules of the services: they are for the signed-in user themself (a token needs `read:notification` or
`write:notification`; listing and watching also read repositories, so a token needs `read:repository` too;
`System` and anonymous actors have no inbox). **Visibility**: a list shows an entry only while the user may
read its repository (the SQL filter of the repository lists, plus the issues switch); entries of a
repository that became unreadable stay in the table but are hidden, and the counters (plain counts of the
user's rows) may still count them until they are marked read. **Budgets**: a list is one query (plus one to
resolve a repository filter), counters one or two, a mark one, independent of the inbox size; the test
`the_inbox_stays_inside_the_query_budget_with_10000_notifications` pins this with 10,000 entries.

## Open

- Pull requests (M13): `reviewer` subscriptions, merged and review events as causes.
- E-mail (E13.3, E13.4, done): the sink above is `cove_core::mail::attach`; see `docs/dev/mail.md`.
- No cleanup of old read entries yet (a purge job later; pinned entries are kept).
- A notification of a thread that was deleted goes with it (`ON DELETE CASCADE`).

## Web (E13.7)

The pages call the services above and decide nothing; see "Inbox, watch and subscribe controls" in
`docs/dev/web.md`. Three services exist for pages that have authorized the issue or repository already and
only need the user's own state in one query: `get_watch_level`, `get_thread_subscription` and
`mark_thread_read`.
