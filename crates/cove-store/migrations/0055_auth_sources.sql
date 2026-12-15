-- Authentication sources (E04.15) and the identities users have at them (E04.12). Forward-only and in the
-- portable subset of docs/dev/database.md.

-- An external way to sign in: an OpenID Connect or OAuth2 provider today, LDAP and SMTP later. `config` is
-- the kind's settings as JSON (a typed enum in cove-core); secret members (client secret, bind password)
-- are stored sealed with the instance key ("enc:v1:...") and never leave the services in clear.
CREATE TABLE auth_sources (
    id           INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    kind         TEXT    NOT NULL,
    name         TEXT    NOT NULL,
    lower_name   TEXT    NOT NULL,
    -- The order of the buttons on the sign-in page and of the password sources' tries; smaller first.
    position     INTEGER NOT NULL,
    enabled      INTEGER NOT NULL DEFAULT 1,
    config       TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL,
    -- The last "test connection": when, whether it worked and a short text (never a secret).
    tested_at    INTEGER,
    test_ok      INTEGER,
    test_message TEXT
);

CREATE UNIQUE INDEX auth_sources_lower_name ON auth_sources (lower_name);
CREATE INDEX auth_sources_position ON auth_sources (position, id);

-- The account of a user at a source. `subject` is the stable identifier the source gives (OIDC `sub`, the
-- GitHub user id, the LDAP entry's unique attribute): never the e-mail address or the login name, which can
-- change hands. Deleting a source ends its identities; deleting a user ends theirs.
CREATE TABLE external_identities (
    id              INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    source_id       INTEGER NOT NULL REFERENCES auth_sources (id) ON DELETE CASCADE,
    subject         TEXT    NOT NULL,
    user_id         INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- What the source called the user when they last signed in (for display only).
    login_name      TEXT    NOT NULL DEFAULT '',
    email           TEXT    NOT NULL DEFAULT '',
    created_at      INTEGER NOT NULL,
    last_sign_in_at INTEGER
);

CREATE UNIQUE INDEX external_identities_subject ON external_identities (source_id, subject);
CREATE INDEX external_identities_user ON external_identities (user_id);
