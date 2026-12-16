-- What the timeline entries of reviews point at (E11.8 to E11.10): the review, the thread and, for a
-- review request, the team. Forward-only and in the portable subset of docs/dev/database.md.
ALTER TABLE issue_timeline ADD COLUMN review_id INTEGER REFERENCES pull_reviews (id) ON DELETE SET NULL;
ALTER TABLE issue_timeline ADD COLUMN thread_id INTEGER REFERENCES pull_review_threads (id) ON DELETE SET NULL;
ALTER TABLE issue_timeline ADD COLUMN team_id   INTEGER REFERENCES teams (id) ON DELETE SET NULL;
CREATE INDEX issue_timeline_review ON issue_timeline (review_id);
CREATE INDEX issue_timeline_thread ON issue_timeline (thread_id);
CREATE INDEX issue_timeline_team ON issue_timeline (team_id);
