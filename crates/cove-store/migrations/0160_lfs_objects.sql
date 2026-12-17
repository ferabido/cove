-- Git LFS objects (E19.1): which large files a repository holds. The bytes live in the object store
-- (content addressed by the SHA-256 the LFS protocol calls the oid, shared with the attachments); a row
-- here says that this repository may read the object and counts its size against the repository's quota.
-- A repository never sees an object another repository uploaded: an object is only reachable through its
-- own rows. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE lfs_objects (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    -- SHA-256 of the content, lowercase hexadecimal: the oid of the pointer file and the key of the object.
    oid           TEXT    NOT NULL,
    size          INTEGER NOT NULL CHECK (size >= 0),
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (repository_id, oid)
);

-- Does any repository still use this object? (The cleanup of the object store asks.)
CREATE INDEX lfs_objects_oid ON lfs_objects (oid);
