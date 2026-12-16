-- Actions runners (E22.1): the external programs (Gitea's act_runner) that connect to the forge, and the
-- tokens that register them. Forward-only and in the portable subset of docs/dev/database.md.
--
-- A runner belongs to one scope: the whole instance, all repositories of one owner (a user or an
-- organization) or one repository. Only the SHA-256 of the runner token and of a registration token is
-- stored; the values are shown once.
CREATE TABLE action_runners (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- Public identity, sent by the runner in `x-runner-uuid`.
    uuid           TEXT    NOT NULL UNIQUE,
    -- Lowercase hex SHA-256 of the secret the runner sends in `x-runner-token`.
    token_hash     TEXT    NOT NULL,
    name           TEXT    NOT NULL,
    scope          TEXT    NOT NULL CHECK (scope IN ('instance', 'owner', 'repository')),
    owner_id       INTEGER REFERENCES users (id) ON DELETE CASCADE,
    repository_id  INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    version        TEXT    NOT NULL DEFAULT '',
    -- JSON array of the labels as declared (`ubuntu-latest:docker://node:20`).
    labels         TEXT    NOT NULL DEFAULT '[]',
    -- JSON array of the capability flags the runner advertises.
    capabilities   TEXT    NOT NULL DEFAULT '[]',
    ephemeral      INTEGER NOT NULL DEFAULT 0 CHECK (ephemeral IN (0, 1)),
    disabled       INTEGER NOT NULL DEFAULT 0 CHECK (disabled IN (0, 1)),
    -- The last call of the runner (any call); NULL: never.
    last_online_at INTEGER,
    -- The last time the runner got a task or reported on one.
    last_active_at INTEGER,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL,
    CHECK ((scope = 'instance' AND owner_id IS NULL AND repository_id IS NULL)
        OR (scope = 'owner' AND owner_id IS NOT NULL AND repository_id IS NULL)
        OR (scope = 'repository' AND repository_id IS NOT NULL))
);
CREATE INDEX action_runners_by_owner ON action_runners (owner_id);
CREATE INDEX action_runners_by_repository ON action_runners (repository_id);

CREATE TABLE action_registration_tokens (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    scope         TEXT    NOT NULL CHECK (scope IN ('instance', 'owner', 'repository')),
    owner_id      INTEGER REFERENCES users (id) ON DELETE CASCADE,
    repository_id INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    -- Lowercase hex SHA-256 of the value.
    token_hash    TEXT    NOT NULL UNIQUE,
    -- NULL: the account is gone.
    created_by    INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at    INTEGER NOT NULL,
    CHECK ((scope = 'instance' AND owner_id IS NULL AND repository_id IS NULL)
        OR (scope = 'owner' AND owner_id IS NOT NULL AND repository_id IS NULL)
        OR (scope = 'repository' AND repository_id IS NOT NULL))
);
-- One registration token per scope: a new one replaces the old one.
CREATE UNIQUE INDEX action_registration_tokens_instance ON action_registration_tokens (scope) WHERE scope = 'instance';
CREATE UNIQUE INDEX action_registration_tokens_owner ON action_registration_tokens (owner_id) WHERE scope = 'owner';
CREATE UNIQUE INDEX action_registration_tokens_repository ON action_registration_tokens (repository_id) WHERE scope = 'repository';

-- Counters that tell a runner whether new tasks may exist (FetchTask `tasks_version`): one row, `jobs`.
CREATE TABLE action_versions (
    name    TEXT    NOT NULL PRIMARY KEY,
    version INTEGER NOT NULL
);
INSERT INTO action_versions (name, version) VALUES ('tasks', 1);
