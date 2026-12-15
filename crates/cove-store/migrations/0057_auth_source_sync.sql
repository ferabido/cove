-- Synchronisation of LDAP sources (E04.13). Forward-only and in the portable subset of docs/dev/database.md.

-- The last run of a source's periodic synchronisation (the job `ldap.sync`): when, whether it worked and a
-- short text (never a secret). A source without a row has never been synchronised, so it is due at once.
CREATE TABLE auth_source_syncs (
    source_id INTEGER NOT NULL PRIMARY KEY REFERENCES auth_sources (id) ON DELETE CASCADE,
    synced_at INTEGER NOT NULL,
    ok        INTEGER NOT NULL,
    message   TEXT    NOT NULL DEFAULT ''
);

-- Accounts the synchronisation disabled because the directory no longer has the person. Only these are
-- enabled again when the person returns: an account an administrator disabled stays disabled.
CREATE TABLE auth_sync_disabled (
    user_id   INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    source_id INTEGER NOT NULL REFERENCES auth_sources (id) ON DELETE CASCADE,
    since     INTEGER NOT NULL,
    PRIMARY KEY (user_id, source_id)
);
