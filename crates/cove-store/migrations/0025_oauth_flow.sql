-- The authorization code flow (E03.14): requests waiting for consent, authorization codes and refresh
-- tokens. Forward-only and in the portable subset of docs/dev/database.md.
--
-- Every secret value (request id, code, refresh token) is stored as a lowercase hex SHA-256 hash; the
-- values have full entropy and live only in the browser's URL, the client's memory and its store.

-- An authorization request the user has not decided yet. Bound to the signed-in user who made it.
CREATE TABLE oauth_authorization_requests (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    request_hash   TEXT    NOT NULL,
    user_id        INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    application_id INTEGER NOT NULL REFERENCES oauth_applications (id) ON DELETE CASCADE,
    -- The redirect URI the code or the error goes to (one of the registered ones).
    redirect_uri   TEXT    NOT NULL,
    -- 1: the request named the redirect URI itself (the token request must repeat it).
    redirect_given INTEGER NOT NULL CHECK (redirect_given IN (0, 1)),
    state          TEXT,
    code_challenge TEXT    NOT NULL,
    scopes         TEXT    NOT NULL,
    -- Comma-separated repository ids; NULL: not restricted.
    repositories   TEXT,
    created_at     INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL
);

CREATE UNIQUE INDEX oauth_authorization_requests_hash ON oauth_authorization_requests (request_hash);
CREATE INDEX oauth_authorization_requests_user ON oauth_authorization_requests (user_id);
CREATE INDEX oauth_authorization_requests_application ON oauth_authorization_requests (application_id);
CREATE INDEX oauth_authorization_requests_expires ON oauth_authorization_requests (expires_at);

-- An authorization code: short-lived, single use, bound to the client, the redirect URI and the PKCE
-- challenge. Once used it keeps its row (with the grant it made) until it has expired, so a second use is
-- recognized and revokes that grant.
CREATE TABLE oauth_codes (
    id             INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    code_hash      TEXT    NOT NULL,
    user_id        INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    application_id INTEGER NOT NULL REFERENCES oauth_applications (id) ON DELETE CASCADE,
    redirect_uri   TEXT    NOT NULL,
    redirect_given INTEGER NOT NULL CHECK (redirect_given IN (0, 1)),
    code_challenge TEXT    NOT NULL,
    scopes         TEXT    NOT NULL,
    repositories   TEXT,
    created_at     INTEGER NOT NULL,
    expires_at     INTEGER NOT NULL,
    -- NULL: not used yet.
    used_at        INTEGER,
    -- The grant the code was exchanged for; NULL before the exchange or after the grant is gone.
    grant_id       INTEGER REFERENCES oauth_grants (id) ON DELETE SET NULL
);

CREATE UNIQUE INDEX oauth_codes_hash ON oauth_codes (code_hash);
CREATE INDEX oauth_codes_user ON oauth_codes (user_id);
CREATE INDEX oauth_codes_application ON oauth_codes (application_id);
CREATE INDEX oauth_codes_grant ON oauth_codes (grant_id);
CREATE INDEX oauth_codes_expires ON oauth_codes (expires_at);

-- A refresh token. Every use rotates it: the row is marked `rotated_at` and a new token is issued. A rotated
-- token presented again means it leaked: the whole grant is revoked.
CREATE TABLE oauth_refresh_tokens (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    grant_id    INTEGER NOT NULL REFERENCES oauth_grants (id) ON DELETE CASCADE,
    token_hash  TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    -- NULL: the current token of the grant.
    rotated_at  INTEGER
);

CREATE UNIQUE INDEX oauth_refresh_tokens_hash ON oauth_refresh_tokens (token_hash);
CREATE INDEX oauth_refresh_tokens_grant ON oauth_refresh_tokens (grant_id);
CREATE INDEX oauth_refresh_tokens_expires ON oauth_refresh_tokens (expires_at);
