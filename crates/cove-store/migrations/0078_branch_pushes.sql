-- Who pushed which branch last, and when (E11.22): the banner "you recently pushed branch X" on the
-- repository page. One row per (repository, user, branch), written by the push hook and deleted with the
-- branch; rows older than a week are pruned by the next push of the repository.
-- Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE branch_pushes (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- The short name of the branch.
    branch        TEXT NOT NULL,
    -- The tip the push left.
    commit_id     TEXT NOT NULL,
    pushed_at     INTEGER NOT NULL,
    PRIMARY KEY (repository_id, user_id, branch)
);
-- "My recent pushes", and the foreign key to users.
CREATE INDEX branch_pushes_by_user ON branch_pushes (user_id, pushed_at);
