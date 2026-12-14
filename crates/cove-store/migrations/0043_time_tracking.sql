-- Time tracking (E10.18): stopwatches, tracked times and estimates. Forward-only and in the portable
-- subset of docs/dev/database.md. The per-repository switch lives in `issue_repo_settings` (0042).

-- A running stopwatch: one per user (the unique index), on one issue.
CREATE TABLE issue_stopwatches (
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    started_at INTEGER NOT NULL,
    PRIMARY KEY (issue_id, user_id)
);
CREATE UNIQUE INDEX issue_stopwatches_user ON issue_stopwatches (user_id);

-- Time spent on an issue, from a stopped stopwatch or entered by hand. The user is NULL once the
-- account is gone (the time stays in the totals).
CREATE TABLE issue_tracked_times (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    user_id    INTEGER REFERENCES users (id) ON DELETE SET NULL,
    seconds    INTEGER NOT NULL CHECK (seconds > 0),
    created_at INTEGER NOT NULL
);
CREATE INDEX issue_tracked_times_issue ON issue_tracked_times (issue_id, id);
CREATE INDEX issue_tracked_times_user ON issue_tracked_times (user_id);

-- The estimate of an issue in seconds; 0: none.
ALTER TABLE issues ADD COLUMN time_estimate_seconds INTEGER NOT NULL DEFAULT 0 CHECK (time_estimate_seconds >= 0);
