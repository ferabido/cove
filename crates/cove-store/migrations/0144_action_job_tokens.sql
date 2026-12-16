-- Job tokens (E22.6): a task has a token (only its SHA-256 is stored) that is valid while the task runs and
-- reads its repository. Forward-only and in the portable subset of docs/dev/database.md.
ALTER TABLE action_tasks ADD COLUMN token_hash TEXT;
CREATE UNIQUE INDEX action_tasks_by_token ON action_tasks (token_hash) WHERE token_hash IS NOT NULL;
