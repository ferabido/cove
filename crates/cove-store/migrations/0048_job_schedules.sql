-- The scheduler's memory (E01.11): when a periodic task last ran and when it runs next, so a restart does
-- not run it twice. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE job_schedules (
    name TEXT PRIMARY KEY,
    last_run_at INTEGER,
    next_run_at INTEGER NOT NULL
);
