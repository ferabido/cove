-- Signing keys (E20.4): OpenPGP public keys and SSH signing keys users register to verify the signatures of
-- their commits and tags. Forward-only and in the portable subset of docs/dev/database.md.
CREATE TABLE signing_keys (
    id          INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind        TEXT    NOT NULL CHECK (kind IN ('openpgp', 'ssh')),
    title       TEXT    NOT NULL,
    -- OpenPGP: the 40 hexadecimal digits of the primary key's fingerprint, upper case.
    -- SSH: `SHA256:...` as `ssh-keygen -l` prints it.
    fingerprint TEXT    NOT NULL,
    key_type    TEXT    NOT NULL,
    bits        INTEGER NOT NULL,
    -- OpenPGP: the armored public key block (re-read at every verification, so that a revocation
    -- or a new expiry date takes effect). SSH: the canonical `<type> <base64>` line.
    public_key  TEXT    NOT NULL,
    -- An SSH key of the key store that was marked for signing; the signing key goes with it.
    ssh_key_id  INTEGER REFERENCES ssh_keys (id) ON DELETE CASCADE,
    created_at  INTEGER NOT NULL
);
CREATE UNIQUE INDEX signing_keys_fingerprint ON signing_keys (fingerprint);
CREATE INDEX signing_keys_user ON signing_keys (user_id, id);
CREATE INDEX signing_keys_ssh_key ON signing_keys (ssh_key_id);

-- The keys a signature may name: the primary key and every subkey of an OpenPGP key (`key_id` is the
-- last 16 hexadecimal digits of the fingerprint, lower case), the fingerprint of the SSH key.
CREATE TABLE signing_key_ids (
    signing_key_id INTEGER NOT NULL REFERENCES signing_keys (id) ON DELETE CASCADE,
    key_id         TEXT    NOT NULL,
    PRIMARY KEY (signing_key_id, key_id)
);
CREATE INDEX signing_key_ids_key ON signing_key_ids (key_id);

-- The addresses of the user IDs of an OpenPGP key; `verified` when the owner has the address verified.
CREATE TABLE signing_key_emails (
    signing_key_id INTEGER NOT NULL REFERENCES signing_keys (id) ON DELETE CASCADE,
    email          TEXT    NOT NULL,
    verified       INTEGER NOT NULL CHECK (verified IN (0, 1)),
    PRIMARY KEY (signing_key_id, email)
);
