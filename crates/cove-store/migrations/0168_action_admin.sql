-- Actions administration (E22.11): Actions as a unit of a repository, and workflows switched off one by one.
ALTER TABLE repositories ADD COLUMN actions_enabled INTEGER NOT NULL DEFAULT 1 CHECK (actions_enabled IN (0, 1));

CREATE TABLE action_disabled_workflows (
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    workflow_file TEXT    NOT NULL,
    PRIMARY KEY (repository_id, workflow_file)
) WITHOUT ROWID;
