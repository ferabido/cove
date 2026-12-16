-- The index for code search across repositories (E16.2): the text files of the default branch of each
-- repository, searched by substring through an FTS5 trigram index. Built and kept by the job
-- `code_index.update` (queued on pushes to the default branch), only while the instance setting
-- `search.code_enabled` is on. Forward-only.
--
-- Not portable on purpose, like the issue search (0019): the FTS5 table is SQLite's. PostgreSQL gets its own
-- trigram index (`pg_trgm`) in the dialect layer of M47; `cove_store::code_index` builds the match.

-- The state of the index of one repository: which commit of which branch it holds.
CREATE TABLE code_index_repos (
    repository_id INTEGER NOT NULL PRIMARY KEY REFERENCES repositories (id) ON DELETE CASCADE,
    branch        TEXT    NOT NULL,
    -- The commit the files below belong to (hex).
    commit_id     TEXT    NOT NULL,
    -- Unix milliseconds, UTC.
    indexed_at    INTEGER NOT NULL,
    file_count    INTEGER NOT NULL,
    byte_count    INTEGER NOT NULL,
    -- The walk or the size limits stopped before every file was indexed.
    truncated     INTEGER NOT NULL CHECK (truncated IN (0, 1))
);

-- One row per indexed file. `blob_id` lets an update skip the files that did not change.
CREATE TABLE code_index_files (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    path          TEXT    NOT NULL,
    blob_id       TEXT    NOT NULL,
    -- The language of the file by its name, lowercase; empty when unknown.
    language      TEXT    NOT NULL,
    size          INTEGER NOT NULL,
    content       TEXT    NOT NULL
);
CREATE UNIQUE INDEX code_index_files_path ON code_index_files (repository_id, path);

-- External content over `code_index_files`, kept in step by the triggers below. The trigram tokenizer
-- matches any substring of three or more characters, without regard to case.
CREATE VIRTUAL TABLE code_index_fts USING fts5 (
    content,
    content = 'code_index_files', content_rowid = 'id', tokenize = 'trigram'
);

CREATE TRIGGER code_index_fts_insert AFTER INSERT ON code_index_files BEGIN
    INSERT INTO code_index_fts (rowid, content) VALUES (new.id, new.content);
END;
CREATE TRIGGER code_index_fts_delete AFTER DELETE ON code_index_files BEGIN
    INSERT INTO code_index_fts (code_index_fts, rowid, content) VALUES ('delete', old.id, old.content);
END;
CREATE TRIGGER code_index_fts_update AFTER UPDATE OF content ON code_index_files BEGIN
    INSERT INTO code_index_fts (code_index_fts, rowid, content) VALUES ('delete', old.id, old.content);
    INSERT INTO code_index_fts (rowid, content) VALUES (new.id, new.content);
END;
