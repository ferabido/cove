-- Viewed marks of the files of a pull request (E11.26): a reviewer ticks off the files they have looked at.
-- The mark remembers the blob the file had on the head when it was ticked, so a later change of the file
-- (a different blob) shows it as not viewed again without anything having to delete the mark.
-- Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE pull_viewed_files (
    issue_id  INTEGER NOT NULL REFERENCES issues (id) ON DELETE CASCADE,
    user_id   INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    path      TEXT NOT NULL,
    -- The blob of the file on the head; empty for a file the pull request deletes.
    blob_id   TEXT NOT NULL,
    viewed_at INTEGER NOT NULL,
    PRIMARY KEY (issue_id, user_id, path)
);
-- The foreign key to users.
CREATE INDEX pull_viewed_files_by_user ON pull_viewed_files (user_id);
