-- Repository topics (E17.7): lowercase words that describe a repository, for discovery. Forward-only and
-- in the portable subset of docs/dev/database.md. The rules of a topic (letters, digits, `-`, at most 35
-- characters, at most 25 per repository) are in `cove_core::topics`.
CREATE TABLE repository_topics (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    topic         TEXT    NOT NULL,
    created_at    INTEGER NOT NULL,
    PRIMARY KEY (repository_id, topic)
);
-- The repositories of a topic; the search of topics scans it in order.
CREATE INDEX repository_topics_topic ON repository_topics (topic, repository_id);
