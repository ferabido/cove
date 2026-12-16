-- Attachments (E15.1, E15.5): files that belong to something else: the assets of a release, the files
-- attached to an issue or to a comment. Forward-only and in the portable subset of docs/dev/database.md.
--
-- The bytes live in the object store (the directory `attachments/` of the data directory, content
-- addressed by `blob_sha256`); two rows with the same content share one object. A row is made when an
-- upload is complete and starts unattached (no parent): the uploader may then reference it from an issue,
-- a comment or a release. An unattached row older than a day is removed by the job `attachments.cleanup`,
-- which also removes objects no row refers to. The parent decides who may read the file (cove_core::attachments);
-- deleting the parent deletes the row, deleting the repository deletes all of its rows.
CREATE TABLE attachments (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- The public name of the attachment in URLs: a random version 4 UUID, lowercase.
    uuid           TEXT    NOT NULL,
    repository_id  INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- Who uploaded it; NULL: the server, or an account that is gone.
    uploader_id    INTEGER REFERENCES users (id) ON DELETE SET NULL,
    -- SHA-256 of the content, lowercase hexadecimal: the key of the object.
    blob_sha256    TEXT    NOT NULL,
    -- The file name the user gave (a plain name, no path), the media type and the size in bytes.
    name           TEXT    NOT NULL,
    content_type   TEXT    NOT NULL,
    size           INTEGER NOT NULL CHECK (size >= 0),
    -- How often a release asset was downloaded.
    download_count INTEGER NOT NULL DEFAULT 0,
    -- At most one parent.
    release_id     INTEGER REFERENCES releases (id) ON DELETE CASCADE,
    issue_id       INTEGER REFERENCES issues (id) ON DELETE CASCADE,
    comment_id     INTEGER REFERENCES issue_timeline (id) ON DELETE CASCADE,
    created_at     INTEGER NOT NULL,
    CHECK ((CASE WHEN release_id IS NULL THEN 0 ELSE 1 END) + (CASE WHEN issue_id IS NULL THEN 0 ELSE 1 END)
        + (CASE WHEN comment_id IS NULL THEN 0 ELSE 1 END) <= 1)
);

CREATE UNIQUE INDEX attachments_uuid ON attachments (uuid);
-- Does any row still use this object?
CREATE INDEX attachments_blob ON attachments (blob_sha256);
CREATE INDEX attachments_repository ON attachments (repository_id, id);
CREATE INDEX attachments_uploader ON attachments (uploader_id);
CREATE INDEX attachments_release ON attachments (release_id, id);
CREATE INDEX attachments_issue ON attachments (issue_id, id);
CREATE INDEX attachments_comment ON attachments (comment_id, id);
-- The unattached rows, oldest first, for the cleanup job.
CREATE INDEX attachments_unattached ON attachments (created_at)
    WHERE release_id IS NULL AND issue_id IS NULL AND comment_id IS NULL;
