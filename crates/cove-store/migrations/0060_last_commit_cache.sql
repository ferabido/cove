-- Cache of last-commit maps (E07.6, docs/dev/code-cache.md): for one directory of one commit of a
-- repository, the commit that last changed each entry. Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- An entry is immutable: the history below a commit never changes, so the map for (repository, commit,
-- directory) is computed once and only `last_used_at` moves afterwards. `entries` is a JSON array of
-- `[name, commit id]` pairs in tree order; only complete maps are stored. `size_bytes` is an estimate of
-- the row's space for the size cap; `last_used_at` orders the eviction (least recently used first).
-- `dir_path` is `''` for the root, else `a/b` without leading or trailing slash.
-- Deleting a repository drops its entries.
CREATE TABLE last_commit_cache (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    commit_id     TEXT    NOT NULL,
    dir_path      TEXT    NOT NULL,
    entries       TEXT    NOT NULL,
    size_bytes    INTEGER NOT NULL,
    created_at    INTEGER NOT NULL,
    last_used_at  INTEGER NOT NULL,
    PRIMARY KEY (repository_id, commit_id, dir_path)
);
-- The eviction scan: oldest use first.
CREATE INDEX last_commit_cache_used ON last_commit_cache (last_used_at);
-- The size of the cache without reading the entries.
CREATE INDEX last_commit_cache_size ON last_commit_cache (size_bytes);
