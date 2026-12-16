-- Auto-merge (E11.28): a pull request that is to be merged as soon as every requirement is met. One row per
-- pull request; the merge is made later by the service, on behalf of the user who scheduled it. Forward-only
-- and in the portable subset of docs/dev/database.md.
CREATE TABLE pull_auto_merges (
    issue_id       INTEGER NOT NULL PRIMARY KEY REFERENCES issues (id) ON DELETE CASCADE,
    -- Who scheduled it: the merge is made with their permissions.
    scheduled_by   INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- The merge style (NULL: the repository's default at the time of the merge), the message and whether
    -- the head branch is deleted.
    style          TEXT,
    title          TEXT,
    message        TEXT,
    delete_branch  INTEGER NOT NULL DEFAULT 0 CHECK (delete_branch IN (0, 1)),
    -- A new push to the head branch cancels the schedule unless this is set.
    keep_on_push   INTEGER NOT NULL DEFAULT 0 CHECK (keep_on_push IN (0, 1)),
    -- The head the schedule was made for.
    head_commit    TEXT    NOT NULL,
    created_at     INTEGER NOT NULL,
    -- What the last attempt found in the way (the code of the first blocker), when it was.
    last_blocker   TEXT,
    last_attempt   INTEGER
);
-- The foreign key to users.
CREATE INDEX pull_auto_merges_by_user ON pull_auto_merges (scheduled_by);
