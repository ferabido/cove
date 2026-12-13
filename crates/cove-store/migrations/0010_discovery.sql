-- Discovery queries (E05.8): sorted searches over repositories and users, paginated by keyset on
-- `(sort column, id)`. Forward-only and in the portable subset of docs/dev/database.md.
--
-- The sort by name is served by `repositories_name` (0004) and `users_lower_name` (0002; the key is unique
-- there, so the id is only a tie-break that never matters). The sorts by time need their own indexes, so a
-- page of "recently updated" never sorts the whole table.
CREATE INDEX repositories_updated ON repositories (updated_at, id);
CREATE INDEX repositories_created ON repositories (created_at, id);
CREATE INDEX users_updated ON users (updated_at, id);
CREATE INDEX users_created ON users (created_at, id);
