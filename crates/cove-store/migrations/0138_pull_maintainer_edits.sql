-- Maintainer edits (E11.32): whether people with write access to the base repository may change the head
-- branch of a pull request that comes from another repository (a fork). On by default, as on the other
-- forges; the author switches it off. Forward-only and in the portable subset of docs/dev/database.md.
ALTER TABLE pull_requests ADD COLUMN allow_maintainer_edits INTEGER NOT NULL DEFAULT 1 CHECK (allow_maintainer_edits IN (0, 1));
