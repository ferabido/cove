-- Dependencies between issues (E10.17): `blocker_id` blocks `issue_id` (the issue cannot be closed while
-- the blocker is open, when the repository setting says so). The two issues may be in different
-- repositories. Deleting either issue removes the row. Forward-only and in the portable subset of
-- docs/dev/database.md.
CREATE TABLE issue_dependencies (
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    blocker_id INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    -- Who added it; NULL: the server, or an account that is gone.
    created_by INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (issue_id, blocker_id),
    CHECK (issue_id <> blocker_id)
);

-- The issues a given issue blocks; also the index of the foreign key `blocker_id`.
CREATE INDEX issue_dependencies_blocker ON issue_dependencies (blocker_id, issue_id);
CREATE INDEX issue_dependencies_created_by ON issue_dependencies (created_by);

-- Per-repository settings of the issues unit beyond the switch itself (E10.17, E10.18). A repository
-- without a row has the defaults named here (the columns' defaults), so nothing is written when a
-- repository is created.
CREATE TABLE issue_repo_settings (
    repository_id INTEGER NOT NULL PRIMARY KEY REFERENCES repositories (id) ON DELETE CASCADE,
    -- An issue with open blockers cannot be closed (Gitea's behaviour when dependencies are enabled).
    block_close_with_open_blockers INTEGER NOT NULL DEFAULT 1 CHECK (block_close_with_open_blockers IN (0, 1)),
    -- Time tracking (migration 0043 uses these): the switch, and whether only writers of the issues
    -- unit may track time (Gitea's `AllowOnlyContributorsToTrackTime`) or everyone who may read.
    time_tracking_enabled INTEGER NOT NULL DEFAULT 1 CHECK (time_tracking_enabled IN (0, 1)),
    time_tracking_writers_only INTEGER NOT NULL DEFAULT 1 CHECK (time_tracking_writers_only IN (0, 1)),
    updated_at INTEGER NOT NULL
);
