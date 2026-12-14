-- Pins, locks and due dates of issues (E10.16). Forward-only and in the portable subset of
-- docs/dev/database.md.

-- The position among the pinned issues of the repository: 1, 2 or 3 (at most three, enforced by
-- `cove_core::issues`; writers are serialized, so no unique index is needed, and none is used because
-- shifting the positions would trip over it). NULL: not pinned.
ALTER TABLE issues ADD COLUMN pin_position INTEGER;
CREATE INDEX issues_pinned ON issues (repository_id, pin_position) WHERE pin_position IS NOT NULL;

-- A locked conversation: only collaborators may comment or react. The reason is optional and one of
-- Gitea's (setting `Repository.Issue.LockReasons`: Too heated, Off-topic, Resolved, Spam).
ALTER TABLE issues ADD COLUMN is_locked INTEGER NOT NULL DEFAULT 0 CHECK (is_locked IN (0, 1));
ALTER TABLE issues ADD COLUMN lock_reason TEXT
    CHECK (lock_reason IS NULL OR lock_reason IN ('off_topic', 'too_heated', 'resolved', 'spam'));

-- The due date (Unix milliseconds, UTC); NULL: none. Overdue is computed (open and past due), never stored.
ALTER TABLE issues ADD COLUMN due_at INTEGER;
CREATE INDEX issues_due ON issues (repository_id, due_at) WHERE due_at IS NOT NULL;
