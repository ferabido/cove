-- Reactions on issues and comments (E10.15). Forward-only and in the portable subset of
-- docs/dev/database.md. Gitea's set (`+1`, `-1`, `laugh`, `hooray`, `confused`, `heart`, `rocket`, `eyes`;
-- models/issues/reaction.go) is checked here as well as in `cove_core::issues`.
--
-- A reaction belongs to an issue (`comment_id` NULL: to the issue itself) or to one of its comments (a
-- comment is an entry of `issue_timeline`). `issue_id` is set for both, so the reactions of a whole
-- conversation are one lookup. Pull requests share the table with the issues (they are rows of `issues`).
-- Deleting the issue, the comment or the user deletes the reactions.
CREATE TABLE issue_reactions (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    comment_id INTEGER REFERENCES issue_timeline (id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    reaction   TEXT    NOT NULL CHECK (reaction IN ('+1', '-1', 'laugh', 'hooray', 'confused', 'heart', 'rocket', 'eyes')),
    -- Unix milliseconds, UTC.
    created_at INTEGER NOT NULL
);

-- One reaction of a kind per user and target. Two indexes, because NULLs are distinct in a unique index.
CREATE UNIQUE INDEX issue_reactions_issue_unique ON issue_reactions (issue_id, user_id, reaction)
    WHERE comment_id IS NULL;
CREATE UNIQUE INDEX issue_reactions_comment_unique ON issue_reactions (comment_id, user_id, reaction)
    WHERE comment_id IS NOT NULL;
-- The reactions of one issue with its comments; also the index of the foreign key `issue_id`.
CREATE INDEX issue_reactions_issue ON issue_reactions (issue_id, comment_id, reaction, created_at, id);
-- The foreign key `user_id`.
CREATE INDEX issue_reactions_user ON issue_reactions (user_id);
