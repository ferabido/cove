-- The persistent job queue (E01.11). A job is `pending` (waiting for `run_at`), `running` (leased by a
-- worker until `lease_until`) or `dead` (out of attempts or failed permanently, kept with `last_error` for
-- inspection). A job that succeeds is deleted. A job with a `unique_key` exists once while it is not dead.
-- Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE jobs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    payload TEXT NOT NULL,
    unique_key TEXT,
    state TEXT NOT NULL CHECK (state IN ('pending', 'running', 'dead')),
    priority INTEGER NOT NULL,
    run_at INTEGER NOT NULL,
    attempts INTEGER NOT NULL,
    max_attempts INTEGER NOT NULL,
    lease_owner TEXT,
    lease_until INTEGER,
    last_error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX jobs_unique_key ON jobs (unique_key) WHERE unique_key IS NOT NULL AND state <> 'dead';
CREATE INDEX jobs_due ON jobs (state, run_at);
CREATE INDEX jobs_name_state ON jobs (name, state);
