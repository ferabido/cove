# The event feed

E03.13. A durable, ordered log of what happens in repositories, for agents that follow a forge and the
source the webhooks are cut from (`hooks.md`). Code: `cove-core/src/feed/`, SQL `cove-store/src/feed.rs`
(migration 0083), tool `get_event_feed` and resource subscriptions in `cove-mcp`.

## Recording

`UnitOfWork::commit` calls `hooks::outbox`, which calls `feed::record` for every event of the command
**inside its transaction**: the feed holds exactly what committed, in commit order, and a crash after the
commit loses nothing (the in-memory bus does not survive one). Recorded: events about repositories
(created, updated, deleted, transferred, pushed, archived, visibility), collaborators, commit statuses, and
issues and pull requests (opened, edited, closed, comments, labels, milestones, assignees, reviews,
threads). Not recorded: accounts, organizations, teams, keys, projects, stars. An entry stores the kind
(`issue.comment_created`), the repository, the thread (issue or pull request and number), the actor and the
event as JSON (ids and names, no text of users). The insert is `INSERT ... SELECT ... FROM repositories`,
so an event of a repository that is gone records nothing. Entries are kept 30 days
(`feed::RETENTION`, purged by the maintenance job).

## Reading

`feed::list_events(ctx, actor, ReadFeed)`: entries after a cursor, oldest first. The cursor is an opaque
position; the cursor of an answer (also an empty one) continues exactly after it, so a poller sees each
entry once. `from_now` starts after the newest entry. Filters: repository, thread, kinds. Entries are
filtered by the same SQL visibility as repository lists (and by the issue/pull request units of the
repository); naming a repository the actor cannot read is `NotFound`. A token needs `read:repository`.

## MCP

- Tool `get_event_feed` (toolset `hooks`): the arguments of `ReadFeed`; answers `items`,
  `next_cursor`, `has_more`.
- Resource subscriptions: a client subscribes to `cove-feed://{owner}/{repo}`, `.../issues/{n}` or
  `.../pulls/{n}` and receives `notifications/resources/updated` when an entry about it is committed.
  Permission is checked when subscribing. The server watches the event bus (`EventBus::watch`, a broadcast
  tap of every delivered envelope); a notification means "something changed", the content is read with the
  resource (`cove-feed://owner/repo?cursor=...`, the same answer as the tool) or the feed tool. The tap is
  in memory: a watcher that falls 1,024 events behind is told about all its subscriptions at once and
  re-reads from its cursor; the durable record is the feed. Only the legacy `resources/subscribe` request
  is implemented (the 2026-07-28 `subscriptions/listen` is not).
