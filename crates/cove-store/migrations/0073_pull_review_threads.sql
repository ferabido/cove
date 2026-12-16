-- Inline comments on the diff of a pull request (E11.8): a thread is anchored to a line or a range of a
-- file on one side of the diff and holds comments; its anchor is moved along when the head moves
-- (docs/dev/pulls.md, "Placement"). Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE pull_review_threads (
    id                INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id          INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    -- The path on the side the thread is about.
    path              TEXT    NOT NULL,
    -- `old`: the file as the merge base has it; `new`: as the head has it.
    side              TEXT    NOT NULL CHECK (side IN ('old', 'new')),
    -- Where the thread was made: the commit and the 1-based lines (never changed).
    original_commit   TEXT    NOT NULL,
    original_start    INTEGER NOT NULL,
    original_end      INTEGER NOT NULL,
    -- Where it is now: the commit the lines below refer to (the head for `new`, the merge base for
    -- `old`) and the lines. While `outdated` they are the last place the lines were found.
    anchor_commit     TEXT    NOT NULL,
    start_line        INTEGER NOT NULL,
    end_line          INTEGER NOT NULL,
    outdated          INTEGER NOT NULL DEFAULT 0 CHECK (outdated IN (0, 1)),
    -- The snapshot of the code at the original place: the text of the lines from `context_first_line` on
    -- (a few lines before the anchor, then the anchored lines; joined with line feeds).
    context_first_line INTEGER NOT NULL,
    context           TEXT    NOT NULL,
    created_at        INTEGER NOT NULL,
    resolved_at       INTEGER,
    resolved_by_id    INTEGER REFERENCES users (id) ON DELETE SET NULL
);
CREATE INDEX pull_review_threads_issue ON pull_review_threads (issue_id, id);
CREATE INDEX pull_review_threads_resolver ON pull_review_threads (resolved_by_id);

CREATE TABLE pull_review_comments (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id    INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    thread_id   INTEGER NOT NULL REFERENCES pull_review_threads (id) ON DELETE CASCADE,
    -- The review that collected the comment; NULL: published at once (a reply outside a review).
    -- Comments of a pending review are seen by its reviewer only.
    review_id   INTEGER REFERENCES pull_reviews (id) ON DELETE CASCADE,
    author_id   INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- User content, stored as given.
    body        TEXT    NOT NULL,
    -- The head commit when the comment was written.
    commit_id   TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    edited_at   INTEGER
);
CREATE INDEX pull_review_comments_thread ON pull_review_comments (thread_id, id);
CREATE INDEX pull_review_comments_review ON pull_review_comments (review_id);
CREATE INDEX pull_review_comments_issue ON pull_review_comments (issue_id);
CREATE INDEX pull_review_comments_author ON pull_review_comments (author_id);
