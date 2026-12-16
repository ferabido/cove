-- Webhooks (E12.1): hooks of a repository, of an owner (an organization or a user: every repository it owns)
-- or of the instance (every repository), and their deliveries. Forward-only and in the portable subset of
-- docs/dev/database.md.
CREATE TABLE webhooks (
    id                   INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    scope                TEXT    NOT NULL CHECK (scope IN ('repository', 'owner', 'system')),
    repository_id        INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    owner_id             INTEGER REFERENCES users (id) ON DELETE CASCADE,
    name                 TEXT    NOT NULL DEFAULT '',
    url                  TEXT    NOT NULL,
    content_type         TEXT    NOT NULL CHECK (content_type IN ('json', 'form')),
    -- The secret and the Authorization header value, sealed with the instance key (`enc:v1:...`); empty: none.
    secret               TEXT    NOT NULL DEFAULT '',
    authorization_header TEXT    NOT NULL DEFAULT '',
    -- Every event, or the listed ones (comma separated hook event names).
    send_everything      INTEGER NOT NULL DEFAULT 0 CHECK (send_everything IN (0, 1)),
    events               TEXT    NOT NULL DEFAULT '',
    -- A glob of the branches a push, create or delete event is sent for; empty: all.
    branch_filter        TEXT    NOT NULL DEFAULT '',
    active               INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_by           INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL,
    CHECK (
        (scope = 'repository' AND repository_id IS NOT NULL AND owner_id IS NULL)
        OR (scope = 'owner' AND owner_id IS NOT NULL AND repository_id IS NULL)
        OR (scope = 'system' AND repository_id IS NULL AND owner_id IS NULL)
    )
);
CREATE INDEX webhooks_by_repository ON webhooks (repository_id, id);
CREATE INDEX webhooks_by_owner ON webhooks (owner_id, id);
CREATE INDEX webhooks_by_creator ON webhooks (created_by);
CREATE INDEX webhooks_by_scope ON webhooks (scope, active);

-- One delivery: a payload for one hook, with the request and response of the last attempt.
CREATE TABLE webhook_deliveries (
    id               INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    webhook_id       INTEGER NOT NULL REFERENCES webhooks (id) ON DELETE CASCADE,
    uuid             TEXT    NOT NULL,
    -- The hook event name (`push`, `issue_assign`, ...).
    event            TEXT    NOT NULL,
    payload          TEXT    NOT NULL,
    -- The feed entry the delivery was cut from, and which of its payloads; NULL for a test delivery and
    -- a redelivery. Makes the dispatch idempotent.
    source_seq       INTEGER,
    source_index     INTEGER NOT NULL DEFAULT 0,
    -- The delivery a redelivery repeats.
    redelivery_of    INTEGER,
    is_test          INTEGER NOT NULL DEFAULT 0 CHECK (is_test IN (0, 1)),
    state            TEXT    NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'succeeded', 'failed')),
    attempts         INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    -- The last attempt.
    delivered_at     INTEGER,
    duration_ms      INTEGER,
    request_url      TEXT    NOT NULL DEFAULT '',
    request_headers  TEXT    NOT NULL DEFAULT '',
    response_status  INTEGER,
    response_headers TEXT    NOT NULL DEFAULT '',
    response_body    TEXT    NOT NULL DEFAULT '',
    error            TEXT    NOT NULL DEFAULT ''
);
CREATE UNIQUE INDEX webhook_deliveries_by_uuid ON webhook_deliveries (uuid);
CREATE UNIQUE INDEX webhook_deliveries_by_source ON webhook_deliveries (webhook_id, source_seq, source_index)
    WHERE source_seq IS NOT NULL;
CREATE INDEX webhook_deliveries_by_hook ON webhook_deliveries (webhook_id, id);
