-- Language statistics of a repository (E07.19): what the job `languages.compute` found in the tip of the
-- default branch. Forward-only and in the portable subset of docs/dev/database.md.
--
-- One JSON text per repository in the row itself, so the repository summary (`get_repository`, the
-- repository header of every page) reads it with the row it reads anyway, without a further query:
-- `{"commit":"<id>","branch":"<name>","computed_at":<unix ms>,"truncated":false,
--   "languages":[{"name":"Rust","bytes":1234,"files":7}, ...]}`, largest first. Empty text: not computed yet.
ALTER TABLE repositories ADD COLUMN languages TEXT NOT NULL DEFAULT '';
