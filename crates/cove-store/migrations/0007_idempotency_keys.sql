-- Idempotency keys of the create tools (E03.7). Forward-only and in the portable subset of docs/dev/database.md.
--
-- A client may pass a key with a create call; a repeat of the call with the same key by the same actor
-- within the retention period returns the first result instead of creating again. The row stores a
-- reference to what was created (its id), never the result itself: a token's value is not kept anywhere.
CREATE TABLE idempotency_keys (
    -- Who: `user:<id>` or `system`.
    actor      TEXT    NOT NULL,
    -- The tool, so the same key can be used for different tools.
    tool       TEXT    NOT NULL,
    key        TEXT    NOT NULL,
    -- The id of the created thing (user, token or repository, by tool).
    result_id  INTEGER NOT NULL,
    -- Unix milliseconds, UTC.
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    PRIMARY KEY (actor, tool, key)
);

CREATE INDEX idempotency_keys_expires ON idempotency_keys (expires_at);
