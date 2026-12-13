-- User accounts (E03.1, E04.1). Forward-only and in the portable subset of docs/dev/database.md.
--
-- Names and e-mail addresses are unique without regard to case: the service stores their lowercase form in
-- `lower_name` and `lower_email`, which carry the unique indexes. AUTOINCREMENT because user ids leave the
-- database (tokens, events, external systems) and must never be reused.
CREATE TABLE users (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    name          TEXT    NOT NULL,
    lower_name    TEXT    NOT NULL,
    email         TEXT    NOT NULL,
    lower_email   TEXT    NOT NULL,
    -- Empty when the user has not given one.
    display_name  TEXT    NOT NULL,
    is_admin      INTEGER NOT NULL CHECK (is_admin IN (0, 1)),
    state         TEXT    NOT NULL CHECK (state IN ('active', 'disabled')),
    -- A PHC string (Argon2id). NULL: the user has no password and cannot sign in with one.
    password_hash TEXT,
    -- Unix milliseconds, UTC.
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);

CREATE UNIQUE INDEX users_lower_name ON users (lower_name);
CREATE UNIQUE INDEX users_lower_email ON users (lower_email);
-- "Is there another active administrator?" (the last administrator cannot be disabled or demoted).
CREATE INDEX users_active_admins ON users (id) WHERE is_admin = 1 AND state = 'active';
