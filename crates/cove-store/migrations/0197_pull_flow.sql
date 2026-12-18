-- How a pull request got its head (E02.15, issue #365): 0 = a branch (of this or another repository), 1 = AGit
-- (`git push origin HEAD:refs/for/<target>`: no head branch, the head is `refs/pull/<n>/head`; `head_branch`
-- holds `<user>/<topic>`). Like Gitea's `PullRequestFlow`. Forward-only and in the portable subset of
-- docs/dev/database.md.
ALTER TABLE pull_requests ADD COLUMN flow INTEGER NOT NULL DEFAULT 0 CHECK (flow IN (0, 1));
