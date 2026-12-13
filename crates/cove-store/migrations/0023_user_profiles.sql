-- Profile and preferences of a user, and the avatar (E04.7). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- A user without a row has the defaults: no biography, no website, the language of the browser, the
-- theme of the system and the identicon. The avatar is a separate table so that reading a profile never
-- loads the picture; it holds the re-encoded PNG only (the upload is never stored).
CREATE TABLE user_profiles (
    user_id    INTEGER NOT NULL PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    biography  TEXT    NOT NULL,
    website    TEXT    NOT NULL,
    -- A language tag (`en`, `de`); empty: follow the browser.
    language   TEXT    NOT NULL,
    -- `system`, `light` or `dark`.
    theme      TEXT    NOT NULL CHECK (theme IN ('system', 'light', 'dark')),
    updated_at INTEGER NOT NULL
);

CREATE TABLE user_avatars (
    user_id      INTEGER NOT NULL PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    content_type TEXT    NOT NULL,
    data         BLOB    NOT NULL,
    updated_at   INTEGER NOT NULL
);
