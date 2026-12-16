-- Review requests (E11.10): a user or a team is asked to review a pull request. A request ends when the
-- reviewer submits a review (a member of a team for the team) or when someone takes it back.
-- Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE pull_review_requests (
    id              INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id        INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    user_id         INTEGER REFERENCES users (id) ON DELETE CASCADE,
    team_id         INTEGER REFERENCES teams (id) ON DELETE CASCADE,
    -- NULL: the server, or an account that is gone.
    requested_by_id INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at      INTEGER NOT NULL,
    -- Exactly one of user and team.
    CHECK ((user_id IS NULL) <> (team_id IS NULL))
);
CREATE UNIQUE INDEX pull_review_requests_user ON pull_review_requests (issue_id, user_id) WHERE user_id IS NOT NULL;
CREATE UNIQUE INDEX pull_review_requests_team ON pull_review_requests (issue_id, team_id) WHERE team_id IS NOT NULL;
-- "Review requested from me", and the foreign keys.
CREATE INDEX pull_review_requests_by_user ON pull_review_requests (user_id, issue_id);
CREATE INDEX pull_review_requests_by_team ON pull_review_requests (team_id, issue_id);
CREATE INDEX pull_review_requests_requester ON pull_review_requests (requested_by_id);
