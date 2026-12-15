-- Deploy keys (E05.7). Forward-only and in the portable subset of docs/dev/database.md.
--
-- Deploy keys live in `ssh_keys` (migration 0035) with `kind = 'deploy'` and a `repository_id`; the unique
-- fingerprint index already makes a key either a user key or a deploy key, once on the instance. A deploy
-- key reads the one repository, and pushes to it only when it is not read-only. `read_only` is 1 for
-- every user key (unused there). `created_by` is the user who added the key; it is cleared when that
-- account is deleted, the key stays.
ALTER TABLE ssh_keys ADD COLUMN read_only INTEGER NOT NULL DEFAULT 1 CHECK (read_only IN (0, 1));
ALTER TABLE ssh_keys ADD COLUMN created_by INTEGER REFERENCES users (id) ON DELETE SET NULL;

CREATE INDEX ssh_keys_repository_id ON ssh_keys (repository_id, id);
