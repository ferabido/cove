-- Cards of projects (E21.1): an issue (or pull request: both are rows of `issues`) in a column of a
-- project, at a `position` inside the column. An issue is in a project at most once. Deleting the issue,
-- the column or the project deletes the card. Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- The order inside a column is `(position, id)`. Positions are spaced apart; a card put between two
-- others gets the middle, and when no room is left the column is renumbered in the same transaction
-- (cove_core::projects). The card names its target by `issue_id` only; a pull request needs no other
-- column because pull requests are rows of `issues` too.
CREATE TABLE project_cards (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    column_id  INTEGER NOT NULL REFERENCES project_columns (id) ON DELETE CASCADE,
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    position   INTEGER NOT NULL,
    -- Who put it there; NULL: the server, or an account that is gone.
    created_by INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX project_cards_issue ON project_cards (project_id, issue_id);
CREATE INDEX project_cards_order ON project_cards (column_id, position, id);
-- The projects of an issue.
CREATE INDEX project_cards_by_issue ON project_cards (issue_id, project_id);
CREATE INDEX project_cards_created_by ON project_cards (created_by);
