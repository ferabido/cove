-- Organization-level labels (E10.21). Forward-only and in the portable subset of docs/dev/database.md.
--
-- An organization (a row of `users` with the kind `organization`) defines labels that every repository it
-- owns can put on its issues, next to the repository's own labels (`labels`, migration 0018). They live in
-- their own table because `labels.repository_id` is NOT NULL and SQLite cannot relax that without
-- rebuilding the table; the ids of the two tables are separate number spaces. A name may exist in both
-- (Gitea's behaviour): `cove_core::issues` shows the origin, and a name resolves to the repository's label
-- first.
CREATE TABLE org_labels (
    id              INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    organization_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name            TEXT    NOT NULL,
    lower_name      TEXT    NOT NULL,
    color           TEXT    NOT NULL,
    description     TEXT    NOT NULL DEFAULT '',
    is_exclusive    INTEGER NOT NULL DEFAULT 0 CHECK (is_exclusive IN (0, 1)),
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);

-- One name per organization; also the index of the foreign key and of the ordered list.
CREATE UNIQUE INDEX org_labels_name ON org_labels (organization_id, lower_name);

-- The organization labels on an issue. Deleting a label or an issue removes the row. A label counts only
-- while the issue's repository is owned by the label's organization (a transferred repository keeps the
-- rows, which stop counting); every query checks that.
CREATE TABLE issue_org_labels (
    issue_id     INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    org_label_id INTEGER NOT NULL REFERENCES org_labels (id) ON DELETE CASCADE,
    created_at   INTEGER NOT NULL,
    PRIMARY KEY (issue_id, org_label_id)
);

CREATE INDEX issue_org_labels_label ON issue_org_labels (org_label_id, issue_id);

-- What the timeline entries `label_added` and `label_removed` of an organization label point at (the name
-- is also kept in `new_value`).
ALTER TABLE issue_timeline ADD COLUMN org_label_id INTEGER REFERENCES org_labels (id) ON DELETE SET NULL;
CREATE INDEX issue_timeline_org_label ON issue_timeline (org_label_id);
