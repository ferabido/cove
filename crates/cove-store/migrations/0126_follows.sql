-- Following users (E17.7). Forward-only and in the portable subset of docs/dev/database.md. A row means
-- `follower_id` follows `followed_id`; both go with their account. No counters: the lists are counted.
CREATE TABLE user_follows (
    follower_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    followed_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (follower_id, followed_id),
    CHECK (follower_id != followed_id)
);
-- The followers of a user, newest first; also the index of the foreign key `followed_id`.
CREATE INDEX user_follows_followed ON user_follows (followed_id, created_at, follower_id);
-- Whom a user follows, newest first.
CREATE INDEX user_follows_follower ON user_follows (follower_id, created_at, followed_id);
