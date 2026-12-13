-- The audit trail of tool calls (E03.9), the base of the audit log (M31). Forward-only and in the portable
-- subset of docs/dev/database.md.
--
-- One row per tool call, written after the call. `actor_kind` is `anonymous`, `system`, `user` or `token`;
-- `user_id` is set for the last two and `token_id` for tokens only. They carry no foreign keys: the trail
-- outlives the accounts and tokens it names, and a purge by age is its only way out. `arguments` is the
-- redacted JSON of the call's arguments (secrets replaced, long strings cut), never the originals.
CREATE TABLE tool_calls (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- Unix milliseconds, UTC: when the call ended.
    at          INTEGER NOT NULL,
    actor_kind  TEXT    NOT NULL,
    user_id     INTEGER,
    token_id    INTEGER,
    tool        TEXT    NOT NULL,
    -- What the call is about (`repository:42`), when the tool says so; NULL otherwise.
    target      TEXT,
    -- `ok` or the code of the error.
    outcome     TEXT    NOT NULL,
    duration_ms INTEGER NOT NULL,
    arguments   TEXT    NOT NULL
);

CREATE INDEX tool_calls_at ON tool_calls (at);
CREATE INDEX tool_calls_user ON tool_calls (user_id, id);
CREATE INDEX tool_calls_tool ON tool_calls (tool, id);
