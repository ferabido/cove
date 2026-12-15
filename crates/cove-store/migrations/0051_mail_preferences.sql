-- Which notification e-mails a user wants (E13.4). Forward-only and in the portable subset of
-- docs/dev/database.md.
--
-- A user is mailed about a notification according to why they got it (the `reason` of the inbox entry),
-- grouped into three classes: `mentions` (they were mentioned or assigned), `participating` (a thread they
-- follow: they opened or commented on it, or followed it) and `watching` (activity of a repository they
-- watch). Only explicit choices are stored; the defaults (mentions on, participating on, watching off)
-- live in `cove_core::mail`. The row goes with the user.
CREATE TABLE mail_preferences (
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    class      TEXT    NOT NULL CHECK (class IN ('mentions', 'participating', 'watching')),
    enabled    INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    -- Unix milliseconds, UTC.
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, class)
);
