-- Labels, milestones, assignees and mentions of issues (E10.4, E10.5, E10.6). Forward-only and in the
-- portable subset of docs/dev/database.md. Everything that belongs to one issue is keyed by `issue_id`
-- with ON DELETE CASCADE.

-- Labels of a repository (organization-wide labels are not part of this milestone). The name is unique
-- per repository case-insensitively (`lower_name`). A name `scope/item` has the scope `scope` (everything
-- before the last `/`); an exclusive label allows only one exclusive label of the same scope on an
-- issue (Gitea's exclusive scopes, models/issues/label.go). The colour is `#rrggbb`, lowercase.
CREATE TABLE labels (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    name          TEXT    NOT NULL,
    lower_name    TEXT    NOT NULL,
    color         TEXT    NOT NULL,
    description   TEXT    NOT NULL DEFAULT '',
    is_exclusive  INTEGER NOT NULL DEFAULT 0 CHECK (is_exclusive IN (0, 1)),
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);

-- One name per repository; also the index of the foreign key `repository_id` and of the ordered list.
CREATE UNIQUE INDEX labels_repository_name ON labels (repository_id, lower_name);

-- The labels on an issue. Deleting a label or an issue removes the row.
CREATE TABLE issue_labels (
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    label_id   INTEGER NOT NULL REFERENCES labels (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (issue_id, label_id)
);

-- Issues by label (filters, counts); also the index of the foreign key.
CREATE INDEX issue_labels_label ON issue_labels (label_id, issue_id);

-- Milestones of a repository. `due_at` is optional (Unix milliseconds, UTC); progress and the overdue
-- state are computed from the issues and the clock, never stored.
CREATE TABLE milestones (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    title         TEXT    NOT NULL,
    lower_title   TEXT    NOT NULL,
    description   TEXT    NOT NULL DEFAULT '',
    due_at        INTEGER,
    is_closed     INTEGER NOT NULL DEFAULT 0 CHECK (is_closed IN (0, 1)),
    closed_at     INTEGER,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);

CREATE UNIQUE INDEX milestones_repository_title ON milestones (repository_id, lower_title);

-- The milestone of an issue (at most one). Deleting the milestone clears it.
ALTER TABLE issues ADD COLUMN milestone_id INTEGER REFERENCES milestones (id) ON DELETE SET NULL;
CREATE INDEX issues_milestone ON issues (milestone_id);

-- The assignees of an issue (several). Deleting the user removes the row.
CREATE TABLE issue_assignees (
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (issue_id, user_id)
);

CREATE INDEX issue_assignees_user ON issue_assignees (user_id, issue_id);

-- The users mentioned (`@name`) in the body of an issue (`comment_id` NULL) or in a comment, resolved when
-- the text was written: only users who exist, are active and may read the issue are stored. Rewritten
-- whenever the text is edited. Deleting a comment removes its rows.
CREATE TABLE issue_mentions (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    issue_id   INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    comment_id INTEGER REFERENCES issue_timeline (id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL
);

CREATE INDEX issue_mentions_user ON issue_mentions (user_id, issue_id);
CREATE INDEX issue_mentions_issue ON issue_mentions (issue_id, comment_id);
CREATE INDEX issue_mentions_comment ON issue_mentions (comment_id);

-- What a timeline entry points at (kinds `label_added`, `label_removed`, `milestoned`, `demilestoned`,
-- `assigned`, `unassigned`). The name of a label or milestone is also kept in `new_value` (the entry then
-- still reads right after the thing is deleted or renamed).
ALTER TABLE issue_timeline ADD COLUMN label_id INTEGER REFERENCES labels (id) ON DELETE SET NULL;
ALTER TABLE issue_timeline ADD COLUMN milestone_id INTEGER REFERENCES milestones (id) ON DELETE SET NULL;
ALTER TABLE issue_timeline ADD COLUMN subject_user_id INTEGER REFERENCES users (id) ON DELETE SET NULL;
CREATE INDEX issue_timeline_label ON issue_timeline (label_id);
CREATE INDEX issue_timeline_milestone ON issue_timeline (milestone_id);
CREATE INDEX issue_timeline_subject ON issue_timeline (subject_user_id);
