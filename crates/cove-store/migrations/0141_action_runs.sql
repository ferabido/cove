-- Actions runs and jobs (E22.2, E22.3): a run is one workflow file triggered by one event on one commit;
-- its jobs are the planned jobs (a matrix makes one job per combination). Forward-only and in the portable
-- subset of docs/dev/database.md.
--
-- States (both tables): `blocked` (waits for the jobs it needs, for an approval or for a concurrency
-- group), `waiting` (can be picked up by a runner), `running`, `success`, `failure`, `cancelled`,
-- `skipped`.
CREATE TABLE action_runs (
    id                 INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id      INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- The number inside the repository (the one the pages show).
    run_number         INTEGER NOT NULL,
    -- Path of the workflow file, as read (`.gitea/workflows/ci.yml`).
    workflow_file      TEXT    NOT NULL,
    workflow_name      TEXT    NOT NULL,
    -- The first line of the commit message, or the title of the pull request.
    title              TEXT    NOT NULL DEFAULT '',
    event              TEXT    NOT NULL,
    -- JSON: what `github.event` holds.
    event_payload      TEXT    NOT NULL DEFAULT '{}',
    git_ref            TEXT    NOT NULL,
    commit_sha         TEXT    NOT NULL,
    -- NULL: the account is gone.
    trigger_user_id    INTEGER REFERENCES users (id) ON DELETE SET NULL,
    status             TEXT    NOT NULL CHECK (status IN ('blocked', 'waiting', 'running', 'success', 'failure', 'cancelled', 'skipped')),
    -- A pull request from a fork waits for a maintainer.
    need_approval      INTEGER NOT NULL DEFAULT 0 CHECK (need_approval IN (0, 1)),
    approved_by        INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- Empty: no concurrency group.
    concurrency_group  TEXT    NOT NULL DEFAULT '',
    cancel_in_progress INTEGER NOT NULL DEFAULT 0 CHECK (cancel_in_progress IN (0, 1)),
    created_at         INTEGER NOT NULL,
    started_at         INTEGER,
    stopped_at         INTEGER,
    updated_at         INTEGER NOT NULL
);
CREATE UNIQUE INDEX action_runs_by_number ON action_runs (repository_id, run_number);
CREATE INDEX action_runs_by_status ON action_runs (status, id);
CREATE INDEX action_runs_by_commit ON action_runs (repository_id, commit_sha);
CREATE INDEX action_runs_by_group ON action_runs (repository_id, concurrency_group) WHERE concurrency_group <> '';
CREATE INDEX action_runs_by_trigger_user ON action_runs (trigger_user_id);

CREATE TABLE action_jobs (
    id               INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    run_id           INTEGER NOT NULL REFERENCES action_runs (id) ON DELETE CASCADE,
    repository_id    INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- The key of the job in the workflow file (with a matrix: the same for every combination).
    job_key          TEXT    NOT NULL,
    -- The display name (`build (linux, 18)`).
    name             TEXT    NOT NULL,
    -- JSON arrays of strings.
    needs            TEXT    NOT NULL DEFAULT '[]',
    runs_on          TEXT    NOT NULL DEFAULT '[]',
    -- The single-job workflow the runner receives (JSON text, which is valid YAML).
    workflow_payload TEXT    NOT NULL,
    -- The job has an `if` that the runner evaluates when a needed job did not succeed.
    has_condition    INTEGER NOT NULL DEFAULT 0 CHECK (has_condition IN (0, 1)),
    status           TEXT    NOT NULL CHECK (status IN ('blocked', 'waiting', 'running', 'success', 'failure', 'cancelled', 'skipped')),
    -- 1 for the first execution; a rerun counts up.
    attempt          INTEGER NOT NULL DEFAULT 1,
    -- The task of the current attempt; NULL: not assigned yet.
    task_id          INTEGER,
    timeout_minutes  INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    started_at       INTEGER,
    stopped_at       INTEGER,
    updated_at       INTEGER NOT NULL
);
CREATE INDEX action_jobs_by_run ON action_jobs (run_id, id);
CREATE INDEX action_jobs_waiting ON action_jobs (status, id) WHERE status = 'waiting';
CREATE INDEX action_jobs_by_repository ON action_jobs (repository_id);
