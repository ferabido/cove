-- Device information of browser sessions (E04.10). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- `device` is a short summary of the user agent ("Firefox on Linux"), never the raw header; `address` is
-- the client address at sign-in as text. Both are empty for sessions created before this migration.
ALTER TABLE sessions ADD COLUMN device TEXT NOT NULL DEFAULT '';
ALTER TABLE sessions ADD COLUMN address TEXT NOT NULL DEFAULT '';
