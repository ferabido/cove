-- The event feed (E03.13): a durable, ordered log of what happened in the repositories, written in the
-- transaction of the command that caused it. Agents read it with a cursor (`seq`), webhooks (0084) are
-- cut from it, and resource subscriptions of the MCP server watch it. Forward-only and in the portable
-- subset of docs/dev/database.md.
CREATE TABLE event_feed (
    -- The cursor: assigned in commit order (one writer), never reused.
    seq           INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- The repository the event is about; the feed holds repository events only.
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- The stable kind of the event (`issue.opened`, `repository.pushed`, `commit_status.created`).
    kind          TEXT    NOT NULL,
    -- The thread the event is about: `issue` or `pull_request`, with its number; NULL for the rest.
    thread_kind   TEXT CHECK (thread_kind IN ('issue', 'pull_request')),
    thread_number INTEGER,
    -- Who caused it: the kind (`anonymous`, `system`, `user`, `token`, `deploy_key`) and the user.
    actor_kind    TEXT    NOT NULL,
    actor_user_id INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- The event as JSON (the serialisation of `cove_core::events::Event`).
    data          TEXT    NOT NULL,
    created_at    INTEGER NOT NULL
);
-- A repository's events in order, and the foreign key to users.
CREATE INDEX event_feed_by_repository ON event_feed (repository_id, seq);
CREATE INDEX event_feed_by_actor ON event_feed (actor_user_id);
-- Pruning by age.
CREATE INDEX event_feed_by_time ON event_feed (created_at);
