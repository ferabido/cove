-- Cache of commit counts (E07.3, docs/dev/code.md): the number of commits in the history of one commit
-- of a repository, optionally limited to the commits that change one path. Forward-only and in the
-- portable subset of docs/dev/database.md.
--
-- A count is immutable: the history below a commit never changes. `path` is '' for the whole history,
-- else the path without leading or trailing slash. The table is capped by the code (oldest rows are
-- deleted first), so it cannot grow without bound. Deleting a repository drops its counts.
CREATE TABLE commit_count_cache (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    commit_id     TEXT    NOT NULL,
    path          TEXT    NOT NULL,
    commit_count  INTEGER NOT NULL,
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (repository_id, commit_id, path)
);
-- The eviction scan: oldest first.
CREATE INDEX commit_count_cache_created ON commit_count_cache (created_at);
