-- Pull requests (E11.1): a pull request is an issue (`issues.kind = 'pull_request'`, numbered with the
-- issues of its repository) with a head and a base branch, a tracked merge base, a draft flag and, once
-- merged, the facts of the merge. Forward-only and in the portable subset of docs/dev/database.md.

-- The per-repository switch of the pull requests unit, as `issues_enabled` is the one of the issues unit
-- (0016). Off, every pull request service answers as if the unit did not exist; the rows stay.
ALTER TABLE repositories
    ADD COLUMN pull_requests_enabled INTEGER NOT NULL DEFAULT 1 CHECK (pull_requests_enabled IN (0, 1));

CREATE TABLE pull_requests (
    -- The issue this pull request is; deleting the issue deletes it.
    issue_id       INTEGER NOT NULL PRIMARY KEY REFERENCES issues (id) ON DELETE CASCADE,
    -- The repository of the issue (kept here for the lookups by branch that a push makes). Head and base
    -- live in this repository (cross-repository pull requests are M15).
    repository_id  INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- Short branch names. The head branch may be deleted and made again; the pull request survives.
    head_branch    TEXT    NOT NULL,
    base_branch    TEXT    NOT NULL,
    -- The tips as last tracked (hexadecimal commit ids). `head_commit` stays at the last known tip while
    -- the head branch does not exist, and `refs/pull/<number>/head` stays there too.
    head_commit    TEXT    NOT NULL,
    base_commit    TEXT    NOT NULL,
    -- The merge base of the two tips when they were last tracked; NULL: unrelated histories.
    merge_base     TEXT,
    -- The head branch does not exist (deleted after the pull request was opened).
    head_deleted   INTEGER NOT NULL DEFAULT 0 CHECK (head_deleted IN (0, 1)),
    is_draft       INTEGER NOT NULL DEFAULT 0 CHECK (is_draft IN (0, 1)),
    -- Merged: when, by whom (NULL: the server, a manual merge or an account that is gone) and the commit
    -- that holds the work on the base branch. Written by the merge services; NULL for a pull request
    -- that was not merged (open, or closed without merging).
    merged_at      INTEGER,
    merged_by_id   INTEGER REFERENCES users (id) ON DELETE SET NULL,
    merge_commit   TEXT
);

-- What a push looks for: the pull requests of a repository that name a changed branch.
CREATE INDEX pull_requests_head ON pull_requests (repository_id, head_branch);
CREATE INDEX pull_requests_base ON pull_requests (repository_id, base_branch);
CREATE INDEX pull_requests_merged_by ON pull_requests (merged_by_id);

-- Entries of the timeline that count commits (a push to the head branch of a pull request).
ALTER TABLE issue_timeline ADD COLUMN commit_count INTEGER;
