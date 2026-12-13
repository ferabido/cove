-- Instance-wide facts as key/value pairs (for example the instance id or the time of the first start).
-- Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE meta (
    key        TEXT    NOT NULL PRIMARY KEY,
    value      TEXT    NOT NULL,
    -- Unix milliseconds, UTC.
    updated_at INTEGER NOT NULL
);
