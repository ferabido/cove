-- Watching and subscriptions (E13.1). Forward-only and in the portable subset of docs/dev/database.md.
-- The rules (who is notified by which event) live in `cove_core::notifications`.

-- How a user follows a repository. Only the levels that differ from the default are stored: no row means
-- `participating` (notified about what the user takes part in). `all` follows every issue and comment of
-- the repository, `ignoring` mutes it completely. A row is deleted with the user or the repository.
CREATE TABLE repository_watches (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    level         TEXT    NOT NULL CHECK (level IN ('all', 'ignoring')),
    -- Unix milliseconds, UTC.
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (repository_id, user_id)
);
-- The repositories a user watches; also the index of the foreign key `user_id`.
CREATE INDEX repository_watches_user ON repository_watches (user_id, repository_id);
-- The users who watch everything of a repository (the recipients of an event, bounded by the service).
CREATE INDEX repository_watches_all ON repository_watches (repository_id, user_id) WHERE level = 'all';

-- A user's subscription to one issue (or pull request: they are rows of `issues`). `subscribed` 1: the
-- user follows the thread; 0: the user muted it (an explicit choice that automatic subscription does not
-- undo, only a direct mention or assignment does). `source` is why the row exists: `manual` (the user
-- chose), or the automatic reasons `author`, `commenter`, `mentioned`, `assigned` (`reviewer` follows with
-- pull requests).
CREATE TABLE issue_subscriptions (
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    subscribed INTEGER NOT NULL CHECK (subscribed IN (0, 1)),
    source     TEXT    NOT NULL CHECK (source IN ('manual', 'author', 'commenter', 'mentioned', 'assigned', 'reviewer')),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (issue_id, user_id)
);
-- The foreign key `user_id`.
CREATE INDEX issue_subscriptions_user ON issue_subscriptions (user_id, issue_id);
-- The subscribers of a thread (the recipients of an event).
CREATE INDEX issue_subscriptions_thread ON issue_subscriptions (issue_id, user_id) WHERE subscribed = 1;

-- What existed before: authors, assignees and commenters follow their issues, the owners of repositories
-- (users, not organizations) watch them. A name that is gone (NULL author) subscribes nobody.
INSERT INTO issue_subscriptions (issue_id, user_id, subscribed, source, created_at)
SELECT id, author_id, 1, 'author', created_at FROM issues WHERE author_id IS NOT NULL
ON CONFLICT (issue_id, user_id) DO NOTHING;

INSERT INTO issue_subscriptions (issue_id, user_id, subscribed, source, created_at)
SELECT issue_id, user_id, 1, 'assigned', created_at FROM issue_assignees WHERE 1 = 1
ON CONFLICT (issue_id, user_id) DO NOTHING;

INSERT INTO issue_subscriptions (issue_id, user_id, subscribed, source, created_at)
SELECT issue_id, actor_id, 1, 'commenter', MIN(created_at) FROM issue_timeline
WHERE kind = 'comment' AND actor_id IS NOT NULL GROUP BY issue_id, actor_id
ON CONFLICT (issue_id, user_id) DO NOTHING;

INSERT INTO repository_watches (repository_id, user_id, level, created_at)
SELECT r.id, r.owner_id, 'all', r.created_at FROM repositories r
JOIN users u ON u.id = r.owner_id WHERE u.kind = 'user'
ON CONFLICT (repository_id, user_id) DO NOTHING;
