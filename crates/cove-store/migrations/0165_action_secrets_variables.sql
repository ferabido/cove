-- Actions secrets and variables (E22.7). Forward-only and in the portable subset of docs/dev/database.md.
--
-- Both belong to one scope like a runner does: the instance, all repositories of one owner (a user or an
-- organization) or one repository. A secret's value is sealed with the instance key (`enc:v1:...`) and never
-- returned; a variable's value is plain text. Names are stored in upper case (they compare without regard
-- to case); the narrowest scope wins when a job reads them.
CREATE TABLE action_secrets (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    scope         TEXT    NOT NULL CHECK (scope IN ('instance', 'owner', 'repository')),
    owner_id      INTEGER REFERENCES users (id) ON DELETE CASCADE,
    repository_id INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    name          TEXT    NOT NULL,
    value         TEXT    NOT NULL,
    description   TEXT    NOT NULL DEFAULT '',
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    CHECK ((scope = 'instance' AND owner_id IS NULL AND repository_id IS NULL)
        OR (scope = 'owner' AND owner_id IS NOT NULL AND repository_id IS NULL)
        OR (scope = 'repository' AND repository_id IS NOT NULL))
);
CREATE UNIQUE INDEX action_secrets_instance ON action_secrets (name) WHERE scope = 'instance';
CREATE UNIQUE INDEX action_secrets_owner ON action_secrets (owner_id, name) WHERE scope = 'owner';
CREATE UNIQUE INDEX action_secrets_repository ON action_secrets (repository_id, name) WHERE scope = 'repository';

CREATE TABLE action_variables (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    scope         TEXT    NOT NULL CHECK (scope IN ('instance', 'owner', 'repository')),
    owner_id      INTEGER REFERENCES users (id) ON DELETE CASCADE,
    repository_id INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    name          TEXT    NOT NULL,
    value         TEXT    NOT NULL,
    description   TEXT    NOT NULL DEFAULT '',
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    CHECK ((scope = 'instance' AND owner_id IS NULL AND repository_id IS NULL)
        OR (scope = 'owner' AND owner_id IS NOT NULL AND repository_id IS NULL)
        OR (scope = 'repository' AND repository_id IS NOT NULL))
);
CREATE UNIQUE INDEX action_variables_instance ON action_variables (name) WHERE scope = 'instance';
CREATE UNIQUE INDEX action_variables_owner ON action_variables (owner_id, name) WHERE scope = 'owner';
CREATE UNIQUE INDEX action_variables_repository ON action_variables (repository_id, name) WHERE scope = 'repository';
