-- The mergeability of pull requests (E11.3): the result of merging two tips in memory, cached by the pair
-- of tips so every pull request, and every later look at the same pair, shares one computation.
-- Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE pull_mergeability (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- Hexadecimal commit ids of the two tips the result belongs to.
    base_commit   TEXT    NOT NULL,
    head_commit   TEXT    NOT NULL,
    -- `mergeable`, `conflict`, `already_merged` or `unrelated`.
    state         TEXT    NOT NULL CHECK (state IN ('mergeable', 'conflict', 'already_merged', 'unrelated')),
    -- The merge base the merge was made against; NULL: unrelated histories.
    merge_base    TEXT,
    -- A JSON array of the conflicting paths (at most 1,000); `conflict_total` is the real number.
    conflicts     TEXT    NOT NULL DEFAULT '[]',
    conflict_total INTEGER NOT NULL DEFAULT 0,
    -- Unix milliseconds, UTC.
    computed_at   INTEGER NOT NULL,
    PRIMARY KEY (repository_id, base_commit, head_commit)
) WITHOUT ROWID;
