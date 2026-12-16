-- Reviews of pull requests (E11.9): a review is made by one reviewer, starts as `pending` (invisible to
-- everyone else, collecting inline comments) and is submitted as an approval, a change request or a
-- comment. A submitted decisive review can be dismissed. Forward-only and in the portable subset of
-- docs/dev/database.md.
CREATE TABLE pull_reviews (
    id                INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id          INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    -- NULL: the reviewer's account is gone; the review stays.
    reviewer_id       INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- `pending` until submitted; then the verdict. Dismissal is separate (`dismissed_at`), so the verdict
    -- stays visible.
    state             TEXT    NOT NULL CHECK (state IN ('pending', 'approved', 'changes_requested', 'commented')),
    -- The text of the review (user content), set when it is submitted.
    body              TEXT    NOT NULL DEFAULT '',
    -- The head commit of the pull request: when the review was started, and at submission the head the
    -- verdict is about (hexadecimal).
    commit_id         TEXT    NOT NULL,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    submitted_at      INTEGER,
    -- The timeline entry the submission wrote.
    timeline_id       INTEGER REFERENCES issue_timeline (id) ON DELETE SET NULL,
    dismissed_at      INTEGER,
    -- NULL with `dismissed_at` set: dismissed by the server (a stale approval) or an account that is gone.
    dismissed_by_id   INTEGER REFERENCES users (id) ON DELETE SET NULL,
    dismissed_message TEXT,
    dismissed_reason  TEXT CHECK (dismissed_reason IN ('manual', 'stale'))
);

-- One pending review per reviewer and pull request.
CREATE UNIQUE INDEX pull_reviews_pending ON pull_reviews (issue_id, reviewer_id) WHERE state = 'pending';
-- The reviews of a pull request, and the foreign keys.
CREATE INDEX pull_reviews_issue ON pull_reviews (issue_id, state, id);
CREATE INDEX pull_reviews_reviewer ON pull_reviews (reviewer_id);
CREATE INDEX pull_reviews_dismisser ON pull_reviews (dismissed_by_id);
CREATE INDEX pull_reviews_timeline ON pull_reviews (timeline_id);

-- Repository setting: a push to the head branch dismisses the approvals given before it.
ALTER TABLE repositories
    ADD COLUMN pull_dismiss_stale_approvals INTEGER NOT NULL DEFAULT 0 CHECK (pull_dismiss_stale_approvals IN (0, 1));
