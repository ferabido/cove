-- Migration from other forges (E18.5): one row per migration job (a source repository copied into a new local
-- one, or a Gitea instance imported), the map of what was copied (so a second run changes nothing) and the
-- users the source's names were mapped to. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE forge_migrations (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- Who started it; their actor runs the job. Deleted with the user.
    owner_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- `gitea`, `forgejo`, `gogs`, `github`, `gitlab`, `gitea_instance`.
    service        TEXT    NOT NULL,
    -- The API base of the source without a trailing slash (`https://github.com`, `https://git.example.org`).
    base_url       TEXT    NOT NULL,
    -- The path of the project at the source (`owner/name`, GitLab: `group/sub/name`).
    source_path    TEXT    NOT NULL,
    -- The repository made here; NULL until the git data is in (and after the repository is deleted).
    repository_id  INTEGER REFERENCES repositories (id) ON DELETE SET NULL,
    -- The name the repository gets and who owns it (`target_owner_id`); the source path's own names by default.
    target_owner_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    target_name    TEXT    NOT NULL,
    -- The API token, sealed with the instance key; empty: none.
    token          TEXT    NOT NULL DEFAULT '',
    -- What to copy and how to map users (JSON; no secrets).
    options        TEXT    NOT NULL DEFAULT '{}',
    -- `queued`, `running`, `done`, `failed` (resumable), `cancelled`.
    state          TEXT    NOT NULL,
    -- The step in progress or next (`git`, `labels`, `milestones`, `issues`, `pulls`, `releases`, `wiki`, `done`)
    -- and where inside it to continue (a page number).
    step           TEXT    NOT NULL DEFAULT 'git',
    cursor         INTEGER NOT NULL DEFAULT 1,
    -- Counts per kind (JSON), what was skipped and why.
    progress       TEXT    NOT NULL DEFAULT '{}',
    -- The reason of a failure, without credentials; empty otherwise.
    error          TEXT    NOT NULL DEFAULT '',
    cancel_requested INTEGER NOT NULL DEFAULT 0 CHECK (cancel_requested IN (0, 1)),
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL,
    finished_at    INTEGER
);
CREATE INDEX forge_migrations_owner ON forge_migrations (owner_id, id);
CREATE INDEX forge_migrations_target_owner ON forge_migrations (target_owner_id);
CREATE INDEX forge_migrations_repository ON forge_migrations (repository_id);

-- What a migration copied: the id at the source (`kind` and `source_id`) and the local row (`local_id`).
CREATE TABLE forge_migration_items (
    migration_id INTEGER NOT NULL REFERENCES forge_migrations (id) ON DELETE CASCADE,
    kind         TEXT    NOT NULL,
    source_id    TEXT    NOT NULL,
    local_id     INTEGER NOT NULL,
    PRIMARY KEY (migration_id, kind, source_id)
);

-- The users of the source and the local users they became: an existing user (by e-mail address or name) or a
-- placeholder account (disabled, no password, no e-mail that can receive mail).
CREATE TABLE forge_migration_users (
    migration_id INTEGER NOT NULL REFERENCES forge_migrations (id) ON DELETE CASCADE,
    source_key   TEXT    NOT NULL,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    placeholder  INTEGER NOT NULL CHECK (placeholder IN (0, 1)),
    PRIMARY KEY (migration_id, source_key)
);
CREATE INDEX forge_migration_users_user ON forge_migration_users (user_id);
