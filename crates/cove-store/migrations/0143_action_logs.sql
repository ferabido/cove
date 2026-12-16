-- Actions logs (E22.4): the log of a task, one row per line. `line` is the index the runner counts (it
-- starts at 0). Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE action_task_logs (
    task_id   INTEGER NOT NULL REFERENCES action_tasks (id) ON DELETE CASCADE,
    line      INTEGER NOT NULL,
    -- The time the runner stamped the line (Unix milliseconds).
    logged_at INTEGER NOT NULL,
    content   TEXT    NOT NULL,
    PRIMARY KEY (task_id, line)
);
