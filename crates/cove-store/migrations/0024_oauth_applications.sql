-- OAuth applications and grants (E03.14, E03.17). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- An application is an OAuth client registered by a user, an organization or the instance. It has a public
-- `client_id` and, when it is confidential, a secret of which only a SHA-256 hash is stored (the secret has
-- full entropy, like an access token). A public client has no secret hash. A grant is what a user
-- consented to for an application: scopes and an optional restriction to repositories. The access tokens
-- issued under a grant carry its id (`access_tokens.oauth_grant_id`), so revoking the grant deletes them
-- at once. AUTOINCREMENT: ids appear in lists and audit entries and must never be reused.
CREATE TABLE oauth_applications (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- Who registered it: `user`, `organization` or `instance`.
    owner_kind  TEXT    NOT NULL CHECK (owner_kind IN ('user', 'organization', 'instance')),
    -- The user or organization (both are rows of `users`); NULL for the instance.
    owner_id    INTEGER REFERENCES users (id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    -- Names are unique per owner without regard to case; the service checks it and stores the lowercase form.
    lower_name  TEXT    NOT NULL,
    client_id   TEXT    NOT NULL,
    -- Lowercase hex SHA-256 of the client secret; NULL: a public client.
    secret_hash TEXT,
    -- Unix milliseconds, UTC.
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE UNIQUE INDEX oauth_applications_client_id ON oauth_applications (client_id);
CREATE INDEX oauth_applications_owner ON oauth_applications (owner_kind, owner_id);

-- The registered redirect URIs of an application, in the order given. Matched exactly.
CREATE TABLE oauth_redirect_uris (
    application_id INTEGER NOT NULL REFERENCES oauth_applications (id) ON DELETE CASCADE,
    position       INTEGER NOT NULL,
    uri            TEXT    NOT NULL,
    PRIMARY KEY (application_id, position)
);

CREATE TABLE oauth_grants (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id        INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    application_id INTEGER NOT NULL REFERENCES oauth_applications (id) ON DELETE CASCADE,
    -- Gitea's comma-separated scope list, normalized by the service.
    scopes         TEXT    NOT NULL,
    -- 1: restricted to the rows of `oauth_grant_repositories`; with no row left it admits no repository.
    restricted     INTEGER NOT NULL CHECK (restricted IN (0, 1)),
    created_at     INTEGER NOT NULL
);

CREATE INDEX oauth_grants_user ON oauth_grants (user_id);
CREATE INDEX oauth_grants_application ON oauth_grants (application_id);

CREATE TABLE oauth_grant_repositories (
    grant_id      INTEGER NOT NULL REFERENCES oauth_grants (id) ON DELETE CASCADE,
    repository_id INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    PRIMARY KEY (grant_id, repository_id)
);

CREATE INDEX oauth_grant_repositories_repository ON oauth_grant_repositories (repository_id);

-- The access tokens of a grant are ordinary access tokens (same table, same scope checks everywhere); this
-- column links them to the grant. NULL: a token a user created by hand.
ALTER TABLE access_tokens ADD COLUMN oauth_grant_id INTEGER REFERENCES oauth_grants (id) ON DELETE CASCADE;

CREATE INDEX access_tokens_oauth_grant ON access_tokens (oauth_grant_id);
