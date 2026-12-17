-- Verification results of commits and tags (E20.5), by object id. A row is valid while its
-- `key_set_version` equals the instance's current one (`meta` key `signing.key_set_version`, raised
-- by every change of keys, addresses and the trust model).
CREATE TABLE signature_cache (
    object_id       TEXT    NOT NULL PRIMARY KEY,
    key_set_version INTEGER NOT NULL,
    state           TEXT    NOT NULL CHECK (state IN ('verified', 'unverified', 'unsigned')),
    reason          TEXT    NOT NULL,
    format          TEXT,
    signer_user_id  INTEGER,
    key_fingerprint TEXT,
    signed_at       INTEGER,
    checked_at      INTEGER NOT NULL
);
CREATE INDEX signature_cache_checked ON signature_cache (checked_at);
