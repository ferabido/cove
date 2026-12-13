-- Sign-ups waiting for an administrator (E04.6). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- Where the registration policy is "open with approval", a new account is created disabled and gets a
-- row here; approving it (or enabling the account) removes the row and activates the account. The
-- policy itself and the e-mail domain allow-list are `meta` entries (`registration.policy`,
-- `registration.email_domains`).
CREATE TABLE pending_registrations (
    user_id    INTEGER NOT NULL PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    -- Unix milliseconds, UTC.
    created_at INTEGER NOT NULL
);
