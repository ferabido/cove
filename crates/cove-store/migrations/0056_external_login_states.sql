-- The state of an external sign-in or link in progress (E04.12): what the callback must find again.
-- Forward-only and in the portable subset of docs/dev/database.md.

-- One row per redirect to a provider. The `state` value travels through the provider and back; only its
-- SHA-256 hash is kept. `binding_hash` is the hash of a random value in the browser's cookie, so a
-- callback from another browser (login CSRF) is refused. A row is used once: the callback deletes it.
CREATE TABLE external_login_states (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    state_hash    TEXT    NOT NULL,
    binding_hash  TEXT    NOT NULL,
    source_id     INTEGER NOT NULL REFERENCES auth_sources (id) ON DELETE CASCADE,
    nonce         TEXT    NOT NULL,
    code_verifier TEXT    NOT NULL,
    -- `sign_in` or `link`.
    purpose       TEXT    NOT NULL,
    -- The user who links an account (purpose `link`).
    user_id       INTEGER REFERENCES users (id) ON DELETE CASCADE,
    redirect_to   TEXT    NOT NULL DEFAULT '/',
    created_at    INTEGER NOT NULL,
    expires_at    INTEGER NOT NULL
);

CREATE UNIQUE INDEX external_login_states_hash ON external_login_states (state_hash);
CREATE INDEX external_login_states_expires ON external_login_states (expires_at);
