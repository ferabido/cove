-- The security log (E20.2), on top of the audit trail of tool calls (0006). Forward-only and in the portable
-- subset of docs/dev/database.md.
--
-- One row per security-relevant event: a sign-in (also a failed one), a change of password, token or key,
-- a change of permissions or memberships, a deletion, a transfer, an administrative action. Like
-- `tool_calls` it carries no foreign keys: the log outlives the accounts it names; a purge by age is its
-- only way out.
--
-- `kind` is a stable dotted name (`auth.sign_in`, `token.created`, `organization.deleted`); `outcome` is
-- `ok`, `failed` or `blocked`. `actor_kind` is `anonymous`, `system`, `user` or `token`; `actor_user_id`
-- is set for the last two and `token_id` for tokens only. `subject_user_id` is the account the event is
-- about (the user whose password changed, who was added to a team), `organization_id` the organization it
-- happened in, `repository_id` the repository. `address` is the client address as text, when the HTTP
-- layer knew it. `details` is JSON with the event's facts; it never holds a secret.
CREATE TABLE security_events (
    id              INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- Unix milliseconds, UTC.
    at              INTEGER NOT NULL,
    kind            TEXT    NOT NULL,
    outcome         TEXT    NOT NULL,
    actor_kind      TEXT    NOT NULL,
    actor_user_id   INTEGER,
    token_id        INTEGER,
    subject_user_id INTEGER,
    organization_id INTEGER,
    repository_id   INTEGER,
    address         TEXT,
    details         TEXT    NOT NULL
);
