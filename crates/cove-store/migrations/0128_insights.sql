-- Repository insights (E17.8): contributors, commit frequency, code frequency and the commit graph of the
-- default branch, computed by a job and cached here as JSON. One row per repository; it goes with the
-- repository. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE repository_insights (
    repository_id INTEGER PRIMARY KEY REFERENCES repositories (id) ON DELETE CASCADE,
    -- The tip the numbers were computed for, and the branch it belongs to.
    commit_id     TEXT    NOT NULL,
    branch        TEXT    NOT NULL,
    computed_at   INTEGER NOT NULL,
    -- The JSON document `cove_core::insights::Insights`.
    data          TEXT    NOT NULL
);
