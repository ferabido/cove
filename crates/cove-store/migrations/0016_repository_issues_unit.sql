-- The per-repository switch of the issues unit (E10.1). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- With the unit off, every issue service answers as if the issues of the repository did not exist
-- (`cove_core::repos::access`, `Unit::Issues`); the issues stay stored and come back when it is switched on.
ALTER TABLE repositories ADD COLUMN issues_enabled INTEGER NOT NULL DEFAULT 1 CHECK (issues_enabled IN (0, 1));
