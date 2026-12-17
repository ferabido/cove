-- Actions artifacts (E22.8): files a job uploads for its run (act_runner's upload-artifact, protocol v4).
-- The content is one object of the content-addressed store (`blob_sha256`, shared with attachments), kept
-- until `expires_at`. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE action_artifacts (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    run_id        INTEGER NOT NULL REFERENCES action_runs (id) ON DELETE CASCADE,
    -- The task that uploads it (the attempt that made it).
    task_id       INTEGER NOT NULL,
    name          TEXT    NOT NULL,
    -- `uploading` until the upload is finalized; then `available`.
    status        TEXT    NOT NULL CHECK (status IN ('uploading', 'available')),
    -- NULL while uploading.
    blob_sha256   TEXT,
    size          INTEGER NOT NULL DEFAULT 0,
    -- JSON array of the block ids in their final order, from the upload's block list; NULL: none sent.
    block_list    TEXT,
    expires_at    INTEGER NOT NULL,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE UNIQUE INDEX action_artifacts_by_name ON action_artifacts (run_id, name);
CREATE INDEX action_artifacts_by_repository ON action_artifacts (repository_id, id);
CREATE INDEX action_artifacts_by_expiry ON action_artifacts (expires_at);
CREATE INDEX action_artifacts_by_blob ON action_artifacts (blob_sha256) WHERE blob_sha256 IS NOT NULL;

-- The pieces of an upload that is not finalized: each is a file in the staging area of the object store.
CREATE TABLE action_artifact_chunks (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    artifact_id INTEGER NOT NULL REFERENCES action_artifacts (id) ON DELETE CASCADE,
    -- The block id of the upload (empty for a plain append).
    block_id    TEXT    NOT NULL DEFAULT '',
    size        INTEGER NOT NULL,
    path        TEXT    NOT NULL,
    created_at  INTEGER NOT NULL
);
CREATE INDEX action_artifact_chunks_by_artifact ON action_artifact_chunks (artifact_id, id);
