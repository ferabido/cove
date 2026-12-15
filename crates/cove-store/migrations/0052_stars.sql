-- Stars (E13.6): a user stars a repository. Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- `repositories.star_count` is the number of rows of `repository_stars` for the repository, kept in the
-- same transaction as every insert and delete (cove_store::stars), so repository lists and the sort by
-- stars read one column. Deleting a user decrements the counts of the repositories they starred before
-- the rows go with the account (cove_store::account::delete_user); deleting a repository drops its rows.
ALTER TABLE repositories ADD COLUMN star_count INTEGER NOT NULL DEFAULT 0;
CREATE INDEX repositories_star_count ON repositories (star_count, id);

CREATE TABLE repository_stars (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (repository_id, user_id)
);
-- Stargazers of a repository, newest first.
CREATE INDEX repository_stars_repository ON repository_stars (repository_id, created_at, user_id);
-- Starred repositories of a user, newest first.
CREATE INDEX repository_stars_user ON repository_stars (user_id, created_at, repository_id);
