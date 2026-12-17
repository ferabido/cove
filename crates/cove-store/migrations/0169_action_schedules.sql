-- The cron entries of the workflows of the default branch (E22.10): refreshed when the default branch moves,
-- read by the job that starts the scheduled runs.
CREATE TABLE action_schedules (
    id            INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    workflow_file TEXT    NOT NULL,
    cron          TEXT    NOT NULL,
    next_run_at   INTEGER NOT NULL,
    UNIQUE (repository_id, workflow_file, cron)
);
CREATE INDEX action_schedules_due ON action_schedules (next_run_at);
