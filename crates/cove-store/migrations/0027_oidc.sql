-- OpenID Connect (E04.4): the instance's signing keys and what the flow carries for ID tokens.
-- Forward-only and in the portable subset of docs/dev/database.md.

-- The keys ID tokens are signed with. Exactly one key is active (`retired_at` NULL); after a rotation the
-- previous key stays published (and so verifies tokens signed with it) until the overlap has passed.
-- `private_key` is the raw secret scalar of the ES256 key: the instance has no secret to encrypt it with,
-- so it is protected like the database file itself and never leaves the process.
CREATE TABLE oidc_keys (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    -- The RFC 7638 thumbprint of the public key.
    kid         TEXT    NOT NULL,
    algorithm   TEXT    NOT NULL,
    -- The public key as a JWK (JSON text).
    public_jwk  TEXT    NOT NULL,
    private_key BLOB    NOT NULL,
    created_at  INTEGER NOT NULL,
    -- NULL: the active key.
    retired_at  INTEGER
);

CREATE UNIQUE INDEX oidc_keys_kid ON oidc_keys (kid);
-- At most one active key per algorithm.
CREATE UNIQUE INDEX oidc_keys_active ON oidc_keys (algorithm) WHERE retired_at IS NULL;

-- The identity scopes (`openid`, `profile`, `email`, `groups`; space-separated), the `nonce` and the time of
-- the user's sign-in travel with the request, the code and the grant.
ALTER TABLE oauth_authorization_requests ADD COLUMN identity_scopes TEXT NOT NULL DEFAULT '';
ALTER TABLE oauth_authorization_requests ADD COLUMN nonce TEXT;
ALTER TABLE oauth_authorization_requests ADD COLUMN auth_time INTEGER;

ALTER TABLE oauth_codes ADD COLUMN identity_scopes TEXT NOT NULL DEFAULT '';
ALTER TABLE oauth_codes ADD COLUMN nonce TEXT;
ALTER TABLE oauth_codes ADD COLUMN auth_time INTEGER;

ALTER TABLE oauth_grants ADD COLUMN identity_scopes TEXT NOT NULL DEFAULT '';
ALTER TABLE oauth_grants ADD COLUMN auth_time INTEGER;
