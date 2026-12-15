-- Projects (E21.1): kanban boards owned by a repository, an organization or a user (Gitea's model,
-- models/project, MIT). Forward-only and in the portable subset of docs/dev/database.md.
--
-- `scope` says who owns the project: `repository` (`repository_id` set), `organization` or `user`
-- (`owner_id` set to the organization or the user). Deleting the owner deletes the project with its
-- columns and cards. `version` counts the changes of the board (columns, cards, the project's own
-- fields): it is the etag a client sends to know whether its picture is current.
CREATE TABLE projects (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    scope         TEXT    NOT NULL CHECK (scope IN ('repository', 'organization', 'user')),
    repository_id INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    owner_id      INTEGER REFERENCES users (id) ON DELETE CASCADE,
    title         TEXT    NOT NULL,
    description   TEXT    NOT NULL DEFAULT '',
    -- `none` (one column, "Uncategorized") or `basic_kanban` (To Do, In Progress, Done).
    template      TEXT    NOT NULL CHECK (template IN ('none', 'basic_kanban')),
    is_closed     INTEGER NOT NULL DEFAULT 0 CHECK (is_closed IN (0, 1)),
    closed_at     INTEGER,
    -- Who created it; NULL: the server, or an account that is gone.
    creator_id    INTEGER REFERENCES users (id) ON DELETE SET NULL,
    version       INTEGER NOT NULL DEFAULT 1,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    CHECK (
        (scope = 'repository' AND repository_id IS NOT NULL AND owner_id IS NULL)
        OR (scope <> 'repository' AND repository_id IS NULL AND owner_id IS NOT NULL)
    )
);

-- The projects of a repository, and of an organization or a user, newest first; also the indexes of the
-- foreign keys.
CREATE INDEX projects_repository ON projects (repository_id, id);
CREATE INDEX projects_owner ON projects (owner_id, scope, id);
CREATE INDEX projects_creator ON projects (creator_id);

-- The columns of a project in order: by `position` (gaps are left so that a column can be put between two
-- others without renumbering), the id breaks ties. Exactly one column of a project is the default (the
-- code keeps that inside one transaction): where a card lands that is added without a column.
CREATE TABLE project_columns (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    title      TEXT    NOT NULL,
    color      TEXT    NOT NULL DEFAULT '',
    position   INTEGER NOT NULL,
    is_default INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX project_columns_order ON project_columns (project_id, position, id);
