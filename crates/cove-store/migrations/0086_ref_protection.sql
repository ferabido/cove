-- Protected branches and tags (E11.16 to E11.19): rules by pattern per repository and the lists of who
-- may push or merge. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE ref_protection_rules (
    id                         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id              INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    kind                       TEXT    NOT NULL CHECK (kind IN ('branch', 'tag')),
    -- A glob: `*` within one path segment, `**` across segments, `?` one character.
    pattern                    TEXT    NOT NULL,
    -- Direct pushes only for the push list (and administrators unless `enforce_admins`).
    restrict_push              INTEGER NOT NULL DEFAULT 0 CHECK (restrict_push IN (0, 1)),
    -- Nobody pushes directly; changes arrive through merging a pull request.
    require_pull_request       INTEGER NOT NULL DEFAULT 0 CHECK (require_pull_request IN (0, 1)),
    allow_force_push           INTEGER NOT NULL DEFAULT 0 CHECK (allow_force_push IN (0, 1)),
    allow_deletion             INTEGER NOT NULL DEFAULT 0 CHECK (allow_deletion IN (0, 1)),
    required_approvals         INTEGER NOT NULL DEFAULT 0 CHECK (required_approvals >= 0),
    -- Approvals about an earlier head do not count.
    dismiss_stale_approvals    INTEGER NOT NULL DEFAULT 0 CHECK (dismiss_stale_approvals IN (0, 1)),
    block_on_changes_requested INTEGER NOT NULL DEFAULT 1 CHECK (block_on_changes_requested IN (0, 1)),
    restrict_merge             INTEGER NOT NULL DEFAULT 0 CHECK (restrict_merge IN (0, 1)),
    -- Context patterns, one per line.
    required_contexts          TEXT    NOT NULL DEFAULT '',
    require_up_to_date         INTEGER NOT NULL DEFAULT 0 CHECK (require_up_to_date IN (0, 1)),
    enforce_admins             INTEGER NOT NULL DEFAULT 0 CHECK (enforce_admins IN (0, 1)),
    created_by                 INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at                 INTEGER NOT NULL,
    updated_at                 INTEGER NOT NULL
);
CREATE UNIQUE INDEX ref_protection_rules_pattern ON ref_protection_rules (repository_id, kind, pattern);
CREATE INDEX ref_protection_rules_creator ON ref_protection_rules (created_by);

-- Who may push (to a branch with `restrict_push`, to a tag) or merge (a branch with `restrict_merge`):
-- a user, a team or a role (`write`: everyone who may write, `admin`: the administrators of the repository).
CREATE TABLE ref_protection_allows (
    id      INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    rule_id INTEGER NOT NULL REFERENCES ref_protection_rules (id) ON DELETE CASCADE,
    purpose TEXT    NOT NULL CHECK (purpose IN ('push', 'merge')),
    subject TEXT    NOT NULL CHECK (subject IN ('user', 'team', 'role')),
    user_id INTEGER REFERENCES users (id) ON DELETE CASCADE,
    team_id INTEGER REFERENCES teams (id) ON DELETE CASCADE,
    role    TEXT CHECK (role IN ('write', 'admin')),
    CHECK (
        (subject = 'user' AND user_id IS NOT NULL AND team_id IS NULL AND role IS NULL)
        OR (subject = 'team' AND team_id IS NOT NULL AND user_id IS NULL AND role IS NULL)
        OR (subject = 'role' AND role IS NOT NULL AND user_id IS NULL AND team_id IS NULL)
    )
);
CREATE INDEX ref_protection_allows_rule ON ref_protection_allows (rule_id, purpose, id);
CREATE INDEX ref_protection_allows_user ON ref_protection_allows (user_id);
CREATE INDEX ref_protection_allows_team ON ref_protection_allows (team_id);
