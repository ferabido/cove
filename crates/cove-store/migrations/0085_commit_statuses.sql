-- Commit statuses (E12.3): the result of a check (a CI run, a linter) for a commit, one row per commit
-- and context that a later report of the same context updates. Forward-only and in the portable subset
-- of docs/dev/database.md.
CREATE TABLE commit_statuses (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- The commit (hexadecimal, lowercase).
    sha           TEXT    NOT NULL,
    -- The name of the check (`ci/build`).
    context       TEXT    NOT NULL,
    state         TEXT    NOT NULL CHECK (state IN ('pending', 'running', 'success', 'failure', 'error', 'warning', 'skipped')),
    target_url    TEXT    NOT NULL DEFAULT '',
    description   TEXT    NOT NULL DEFAULT '',
    -- NULL: the account is gone.
    creator_id    INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE UNIQUE INDEX commit_statuses_by_context ON commit_statuses (repository_id, sha, context);
CREATE INDEX commit_statuses_by_creator ON commit_statuses (creator_id);
