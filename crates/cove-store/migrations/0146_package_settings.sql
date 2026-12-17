-- Package quotas and cleanup rules per owner (E23.1). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- `quota_bytes` is the most a user or an organization may store in packages (the sum over the distinct
-- blobs of its files); 0 means no limit. Only administrators change it (`cove_core::packages`). A cleanup
-- rule removes old versions of one package type of an owner (Gitea's `package_cleanup_rule`, MIT): the job
-- `packages.cleanup` keeps the newest `keep_count` versions and those matching `keep_pattern`, and removes
-- the others that are older than `remove_days` days and match `remove_pattern` (when set). Patterns are
-- globs (`*`, `?`) over the version, or over `name:version` when `match_full_name` is set.
CREATE TABLE package_owner_settings (
    owner_id    INTEGER NOT NULL PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    quota_bytes INTEGER NOT NULL DEFAULT 0 CHECK (quota_bytes >= 0),
    updated_at  INTEGER NOT NULL
);

CREATE TABLE package_cleanup_rules (
    id               INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    owner_id         INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    type             TEXT    NOT NULL,
    enabled          INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    keep_count       INTEGER NOT NULL DEFAULT 0 CHECK (keep_count >= 0),
    keep_pattern     TEXT    NOT NULL DEFAULT '',
    remove_days      INTEGER NOT NULL DEFAULT 0 CHECK (remove_days >= 0),
    remove_pattern   TEXT    NOT NULL DEFAULT '',
    match_full_name  INTEGER NOT NULL DEFAULT 0 CHECK (match_full_name IN (0, 1)),
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);

CREATE UNIQUE INDEX package_cleanup_rules_owner_type ON package_cleanup_rules (owner_id, type);
