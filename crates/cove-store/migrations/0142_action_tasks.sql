-- Actions tasks (E22.3): the execution of a job by a runner. A rerun makes a new task. Steps and outputs
-- belong to the task. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE action_tasks (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    job_id        INTEGER NOT NULL REFERENCES action_jobs (id) ON DELETE CASCADE,
    run_id        INTEGER NOT NULL REFERENCES action_runs (id) ON DELETE CASCADE,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- NULL: the runner was deleted.
    runner_id     INTEGER REFERENCES action_runners (id) ON DELETE SET NULL,
    attempt       INTEGER NOT NULL DEFAULT 1,
    status        TEXT    NOT NULL CHECK (status IN ('waiting', 'running', 'success', 'failure', 'cancelled', 'skipped')),
    -- How many log lines were received (the next line index the server expects).
    log_length    INTEGER NOT NULL DEFAULT 0,
    -- The runner said it has no more log lines.
    log_complete  INTEGER NOT NULL DEFAULT 0 CHECK (log_complete IN (0, 1)),
    created_at    INTEGER NOT NULL,
    started_at    INTEGER,
    stopped_at    INTEGER,
    -- The last report of the runner (state or log); a task without one for too long is abandoned.
    last_seen_at  INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX action_tasks_by_job ON action_tasks (job_id);
CREATE INDEX action_tasks_by_run ON action_tasks (run_id);
CREATE INDEX action_tasks_by_runner ON action_tasks (runner_id);
CREATE INDEX action_tasks_running ON action_tasks (status, last_seen_at) WHERE status = 'running';

CREATE TABLE action_task_steps (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    task_id     INTEGER NOT NULL REFERENCES action_tasks (id) ON DELETE CASCADE,
    -- The position in the display order.
    position    INTEGER NOT NULL,
    name        TEXT    NOT NULL DEFAULT '',
    -- `setup`, `main`, `cleanup` ... (the stage the runner reports); empty when unknown.
    stage       TEXT    NOT NULL DEFAULT '',
    -- 'waiting' until the runner reports a result.
    status      TEXT    NOT NULL CHECK (status IN ('waiting', 'running', 'success', 'failure', 'cancelled', 'skipped')),
    -- The first log line of the step and how many lines it has.
    log_index   INTEGER NOT NULL DEFAULT 0,
    log_length  INTEGER NOT NULL DEFAULT 0,
    started_at  INTEGER,
    stopped_at  INTEGER
);
CREATE UNIQUE INDEX action_task_steps_by_position ON action_task_steps (task_id, position);

-- Outputs a job declares for the jobs that need it.
CREATE TABLE action_task_outputs (
    task_id INTEGER NOT NULL REFERENCES action_tasks (id) ON DELETE CASCADE,
    name    TEXT    NOT NULL,
    value   TEXT    NOT NULL,
    PRIMARY KEY (task_id, name)
);
