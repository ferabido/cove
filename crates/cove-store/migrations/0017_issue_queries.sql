-- Issue queries (E10.2): indexes for the lists of `cove_core::issues::list_issues`. Forward-only and in the
-- portable subset of docs/dev/database.md.
--
-- A list of one repository filters on `repository_id`, then on the state (`is_closed`) and is ordered by
-- one sort key, with the id as tie-break (keyset pagination on `(key, id)`); each index serves one sort,
-- so a page reads the page, not the repository. `kind` is not part of the keys: in a repository nearly
-- every row is of the listed kind, and the rows of the other one are skipped on the way.
CREATE INDEX issues_repository_state_created  ON issues (repository_id, is_closed, created_at, id);
CREATE INDEX issues_repository_state_updated  ON issues (repository_id, is_closed, updated_at, id);
CREATE INDEX issues_repository_state_comments ON issues (repository_id, is_closed, comment_count, id);
-- The same without a state filter ("all").
CREATE INDEX issues_repository_created ON issues (repository_id, created_at, id);
CREATE INDEX issues_repository_updated ON issues (repository_id, updated_at, id);
-- "My issues" across repositories: by author, newest first.
CREATE INDEX issues_author_updated ON issues (author_id, updated_at, id);
CREATE INDEX issues_author_created ON issues (author_id, created_at, id);
