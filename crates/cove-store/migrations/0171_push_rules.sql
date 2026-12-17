-- E06.13: declarative push rules defined by administrators, evaluated in-process on every push.
-- repository_id NULL: the rule applies to every repository.
CREATE TABLE push_rules (
    id                  INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id       INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    name                TEXT    NOT NULL DEFAULT '',
    -- A glob matched against the full reference name (`refs/heads/release/*`).
    ref_glob            TEXT    NOT NULL,
    -- Comma separated: create, update, force_update, delete.
    actions             TEXT    NOT NULL,
    -- When set the push is allowed if the client sent this push option (`git push -o <name>`).
    require_push_option TEXT    NOT NULL DEFAULT '',
    -- The sentence shown to the client; may be empty.
    message             TEXT    NOT NULL DEFAULT '',
    active              INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_by          INTEGER REFERENCES users (id) ON DELETE SET NULL,
    created_at          INTEGER NOT NULL
);
CREATE INDEX push_rules_by_repository ON push_rules (repository_id, id);
