-- Account deletion with a grace period (E04.11). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- A user who asks to delete the account is disabled and gets `deletion_due_at`, the time from which the
-- purge job deletes the row. NULL: no deletion is pending. Signing in with the right password (or an
-- administrator) cancels it. Issues and comments the user wrote stay: their `author_id` / `actor_id`
-- columns are `ON DELETE SET NULL`, which is how the interfaces show the "ghost" user (as Gitea does).
ALTER TABLE users ADD COLUMN deletion_due_at INTEGER;

-- The purge job finds the users that are due.
CREATE INDEX users_deletion_due ON users (deletion_due_at) WHERE deletion_due_at IS NOT NULL;
