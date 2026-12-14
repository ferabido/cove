-- SSH public keys (E06.8). Forward-only and in the portable subset of docs/dev/database.md.
--
-- One table holds the keys of users and, later (E05.7), the deploy keys bound to one repository, so a
-- single unique index on the fingerprint makes a key unique across the whole instance: a key cannot be
-- both a user key and a deploy key, and not two users' keys either. A user key has `user_id` and no
-- `repository_id`; a deploy key the other way round (E05.7 adds its own columns, such as read-only).
-- `fingerprint` is the SHA-256 fingerprint as OpenSSH prints it (`SHA256:` and 43 base64 characters
-- without padding); `public_key` is the canonical `<type> <base64>` text without the comment, which is
-- kept as the title when none is given. AUTOINCREMENT: key ids appear in events and are never reused.
CREATE TABLE ssh_keys (
    id            INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    kind          TEXT    NOT NULL CHECK (kind IN ('user', 'deploy')),
    user_id       INTEGER REFERENCES users (id) ON DELETE CASCADE,
    repository_id INTEGER REFERENCES repositories (id) ON DELETE CASCADE,
    title         TEXT    NOT NULL,
    key_type      TEXT    NOT NULL,
    -- Size in bits for RSA and ECDSA keys, 256 for Ed25519.
    bits          INTEGER NOT NULL,
    fingerprint   TEXT    NOT NULL,
    public_key    TEXT    NOT NULL,
    created_at    INTEGER NOT NULL,
    -- NULL: never used. Updated at most once a minute.
    last_used_at  INTEGER,
    CHECK (
        (kind = 'user' AND user_id IS NOT NULL AND repository_id IS NULL)
        OR (kind = 'deploy' AND user_id IS NULL AND repository_id IS NOT NULL)
    )
);

CREATE UNIQUE INDEX ssh_keys_fingerprint ON ssh_keys (fingerprint);
CREATE INDEX ssh_keys_user ON ssh_keys (user_id, id);
CREATE INDEX ssh_keys_repository ON ssh_keys (repository_id);
