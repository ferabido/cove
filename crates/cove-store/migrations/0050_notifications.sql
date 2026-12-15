-- The notification inbox (E13.2). Forward-only and in the portable subset of docs/dev/database.md.
--
-- One entry per user and thread (issue or pull request): a later event on the same thread updates the
-- entry (latest kind, actor, time; it turns unread again) instead of adding another. Created by the
-- subscriber of `cove_core::notifications` after the event's commit.
CREATE TABLE notifications (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    issue_id      INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    -- 1: not read yet. A new event sets it again.
    unread        INTEGER NOT NULL CHECK (unread IN (0, 1)),
    -- 1: the user pinned the entry; it stays on top of the pinned tab and is never swept.
    pinned        INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0, 1)),
    -- The latest event that touched the entry: its stable kind (`issue.comment_created`, ...), why the user
    -- got it (`mentioned`, `assigned`, `subscribed`, `watching`), who caused it (NULL: the server, or an
    -- account that is gone) and the comment, when there is one.
    kind          TEXT    NOT NULL,
    reason        TEXT    NOT NULL CHECK (reason IN ('mentioned', 'assigned', 'subscribed', 'watching')),
    actor_id      INTEGER REFERENCES users (id) ON DELETE SET NULL,
    comment_id    INTEGER REFERENCES issue_timeline (id) ON DELETE SET NULL,
    -- Unix milliseconds, UTC: when the entry was first made and when the latest event touched it.
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);

-- One entry per user and thread; also what the upsert hits.
CREATE UNIQUE INDEX notifications_thread ON notifications (user_id, issue_id);
-- The inbox in order, and the page after a cursor.
CREATE INDEX notifications_user_updated ON notifications (user_id, updated_at DESC, id DESC);
-- The unread counters and the unread list: only unread entries are in it.
CREATE INDEX notifications_unread ON notifications (user_id, repository_id, updated_at DESC, id DESC) WHERE unread = 1;
-- The pinned entries.
CREATE INDEX notifications_pinned ON notifications (user_id, updated_at DESC, id DESC) WHERE pinned = 1;
-- The entries of one repository (filter, marking a repository read); also the foreign key `repository_id`.
CREATE INDEX notifications_repository ON notifications (user_id, repository_id, updated_at DESC, id DESC);
-- The foreign keys `issue_id`, `actor_id` and `comment_id`.
CREATE INDEX notifications_issue ON notifications (issue_id);
CREATE INDEX notifications_actor ON notifications (actor_id);
CREATE INDEX notifications_comment ON notifications (comment_id);
