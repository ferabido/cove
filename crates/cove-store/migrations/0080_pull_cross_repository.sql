-- Pull requests from forks (E11.14). Forward-only and in the portable subset of docs/dev/database.md.
--
-- `repository_id` stays the repository of the issue: the base. `head_repository_id` is the repository the head
-- branch lives in when it is another one (a fork or the parent); NULL for the head in the same repository and
-- also after that repository was deleted. `head_repository_label` (`owner/name` when the pull request was
-- opened or last tracked) is NULL for a pull request inside one repository and is what remains of the
-- name once the head repository is gone. A pull request with a label is a cross-repository one.
--
-- The head objects live in the base repository under `refs/pull/<n>/head` (fetched in-process when the
-- pull request is opened and whenever the head repository is pushed to), so the pull request survives
-- the deletion of the fork.
ALTER TABLE pull_requests ADD COLUMN head_repository_id INTEGER REFERENCES repositories (id) ON DELETE SET NULL;
ALTER TABLE pull_requests ADD COLUMN head_repository_label TEXT;

-- What a push to the head repository looks for, and the foreign key.
CREATE INDEX pull_requests_head_repository ON pull_requests (head_repository_id, head_branch);
