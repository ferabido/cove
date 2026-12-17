-- Blocking users (E09.16): a user or an organization (both are rows of `users`) blocks another user. A row
-- means `blocker_id` does not want `blocked_id` to follow or work with it. Forward-only and in the portable
-- subset of docs/dev/database.md.
CREATE TABLE user_blocks (
    blocker_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    blocked_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    note       TEXT    NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    PRIMARY KEY (blocker_id, blocked_id),
    CHECK (blocker_id != blocked_id)
);
-- The blocks of an owner, newest first.
CREATE INDEX user_blocks_by_blocker ON user_blocks (blocker_id, created_at, blocked_id);
-- The index of the foreign key `blocked_id`.
CREATE INDEX user_blocks_by_blocked ON user_blocks (blocked_id);
