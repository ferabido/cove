-- The e-mail addresses of a user (E13.5). Forward-only and in the portable subset of docs/dev/database.md.
--
-- Every address of a user has a row, the primary one too (`is_primary`); `users.email` and
-- `users.lower_email` stay the primary address, kept in step by the service layer (they are what sign-in and
-- the rest of the code look up). `verified_at` is set when the owner followed the link mailed to the
-- address (or an administrator vouched for it); only a verified primary address receives notifications and
-- password reset links. `public` lets others see a verified address on the profile. `lower_email` is unique
-- over all rows: an address belongs to one account, verified or not.
CREATE TABLE user_emails (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    email       TEXT    NOT NULL,
    lower_email TEXT    NOT NULL UNIQUE,
    is_primary  INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
    -- Unix milliseconds, UTC; NULL while unverified.
    verified_at INTEGER,
    public      INTEGER NOT NULL DEFAULT 0 CHECK (public IN (0, 1)),
    created_at  INTEGER NOT NULL
);

CREATE INDEX user_emails_user ON user_emails (user_id);
-- One primary address per user.
CREATE UNIQUE INDEX user_emails_primary ON user_emails (user_id) WHERE is_primary = 1;

-- The addresses that exist are the primary ones, taken as verified (an administrator or the user gave them
-- before verification existed).
INSERT INTO user_emails (user_id, email, lower_email, is_primary, verified_at, public, created_at)
SELECT id, email, lower_email, 1, created_at, 0, created_at FROM users WHERE kind = 'user' AND email <> '';
