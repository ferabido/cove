-- Repository features and limits (E05.22): the releases and wiki units can be switched off like the issues
-- and pull requests units, a repository can be a template, and a site administrator can limit its size.
-- Forward-only and in the portable subset of docs/dev/database.md.
ALTER TABLE repositories ADD COLUMN releases_enabled INTEGER NOT NULL DEFAULT 1 CHECK (releases_enabled IN (0, 1));
ALTER TABLE repositories ADD COLUMN wiki_enabled INTEGER NOT NULL DEFAULT 1 CHECK (wiki_enabled IN (0, 1));
ALTER TABLE repositories ADD COLUMN is_template INTEGER NOT NULL DEFAULT 0 CHECK (is_template IN (0, 1));
-- Megabytes the repository may grow to; 0: the instance's limit (if any) applies.
ALTER TABLE repositories ADD COLUMN size_limit_mb INTEGER NOT NULL DEFAULT 0 CHECK (size_limit_mb >= 0);
