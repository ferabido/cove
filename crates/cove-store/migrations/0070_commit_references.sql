-- Commits that mention an issue (E10.8). Forward-only.
--
-- A commit that names an issue (`#12`, `owner/repo#12`, `fixes #12`) adds an entry of kind `commit_referenced`
-- to the issue's timeline: `ref_repo_id` is the repository the commit lives in, `body` the commit id (hex),
-- `old_value` its summary line and `new_value` what the push did (`reference`, `close`, `reopen`).
-- One entry per (issue, repository, commit): a commit pushed to another branch or pushed again adds none,
-- and the unique index is what makes the job that writes them idempotent.
ALTER TABLE issue_timeline ADD COLUMN ref_repo_id INTEGER REFERENCES repositories (id) ON DELETE CASCADE;
CREATE UNIQUE INDEX issue_timeline_commit_ref ON issue_timeline (issue_id, ref_repo_id, body)
    WHERE kind = 'commit_referenced';
