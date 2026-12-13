-- References between issues (E10.7) and the full-text index of issues (E10.2). Forward-only.
--
-- Not portable on purpose: the FTS5 tables below are SQLite's. PostgreSQL gets its own search
-- (a `tsvector` column and a GIN index) in the dialect layer of M47; the services do not know the
-- difference, `cove_store::issues` builds the match expression.

-- A reference is an entry of the timeline of the *target* issue (kind `referenced`): `ref_issue_id` is the
-- issue (or pull request) whose body or comment mentions the target, `ref_comment_id` the comment (NULL:
-- the body). One entry per (source, comment, target); the entry goes with the source issue or comment.
ALTER TABLE issue_timeline ADD COLUMN ref_issue_id   INTEGER REFERENCES issues (id) ON DELETE CASCADE;
ALTER TABLE issue_timeline ADD COLUMN ref_comment_id INTEGER REFERENCES issue_timeline (id) ON DELETE CASCADE;
CREATE INDEX issue_timeline_ref_issue   ON issue_timeline (ref_issue_id, ref_comment_id);
CREATE INDEX issue_timeline_ref_comment ON issue_timeline (ref_comment_id);

-- Titles and bodies: external content over `issues`, kept in step by the triggers below.
CREATE VIRTUAL TABLE issue_search USING fts5 (
    title, body,
    content = 'issues', content_rowid = 'id', tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER issue_search_insert AFTER INSERT ON issues BEGIN
    INSERT INTO issue_search (rowid, title, body) VALUES (new.id, new.title, new.body);
END;
CREATE TRIGGER issue_search_delete AFTER DELETE ON issues BEGIN
    INSERT INTO issue_search (issue_search, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
END;
CREATE TRIGGER issue_search_update AFTER UPDATE OF title, body ON issues BEGIN
    INSERT INTO issue_search (issue_search, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
    INSERT INTO issue_search (rowid, title, body) VALUES (new.id, new.title, new.body);
END;

-- Comments: external content over `issue_timeline`; only the entries of kind `comment` are indexed.
CREATE VIRTUAL TABLE issue_comment_search USING fts5 (
    body,
    content = 'issue_timeline', content_rowid = 'id', tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER issue_comment_search_insert AFTER INSERT ON issue_timeline WHEN new.kind = 'comment' BEGIN
    INSERT INTO issue_comment_search (rowid, body) VALUES (new.id, new.body);
END;
CREATE TRIGGER issue_comment_search_delete AFTER DELETE ON issue_timeline WHEN old.kind = 'comment' BEGIN
    INSERT INTO issue_comment_search (issue_comment_search, rowid, body) VALUES ('delete', old.id, old.body);
END;
CREATE TRIGGER issue_comment_search_update AFTER UPDATE OF body ON issue_timeline WHEN new.kind = 'comment' BEGIN
    INSERT INTO issue_comment_search (issue_comment_search, rowid, body) VALUES ('delete', old.id, old.body);
    INSERT INTO issue_comment_search (rowid, body) VALUES (new.id, new.body);
END;

-- Issues and comments that exist already.
INSERT INTO issue_search (issue_search) VALUES ('rebuild');
INSERT INTO issue_comment_search (rowid, body) SELECT id, body FROM issue_timeline WHERE kind = 'comment';
