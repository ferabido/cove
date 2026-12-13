-- Passkeys and security keys (WebAuthn, E04.9). Forward-only and in the portable subset of
-- docs/dev/database.md.

-- A credential of a user. `kind` is `passkey` (a discoverable credential that signs in without a password,
-- user verification required) or `security_key` (a second factor, user presence is enough).
-- `public_key` is the COSE_Key as the authenticator made it, `algorithm` its COSE algorithm (-7 ES256, -8
-- EdDSA, -257 RS256). `sign_count` is the last counter seen (0: the authenticator has none).
CREATE TABLE webauthn_credentials (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name          TEXT    NOT NULL,
    kind          TEXT    NOT NULL,
    credential_id BLOB    NOT NULL,
    public_key    BLOB    NOT NULL,
    algorithm     INTEGER NOT NULL,
    sign_count    INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    last_used_at  INTEGER
);

CREATE UNIQUE INDEX webauthn_credentials_credential ON webauthn_credentials (credential_id);
CREATE INDEX webauthn_credentials_user ON webauthn_credentials (user_id);

-- A ceremony that was started and waits for the authenticator's answer: the challenge is single use and
-- lives a few minutes. `purpose` is `register`, `passkey` (sign in without a password) or `second_factor`;
-- `user_id` is NULL for `passkey` (the credential tells who signs in); `kind` is the kind to register.
CREATE TABLE webauthn_ceremonies (
    id         INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    token_hash TEXT    NOT NULL,
    purpose    TEXT    NOT NULL,
    user_id    INTEGER REFERENCES users (id) ON DELETE CASCADE,
    kind       TEXT,
    challenge  BLOB    NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX webauthn_ceremonies_hash ON webauthn_ceremonies (token_hash);
CREATE INDEX webauthn_ceremonies_expires ON webauthn_ceremonies (expires_at);
