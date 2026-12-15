-- SSH keys that come from an authentication source (E04.13: the LDAP attribute with the public keys).
-- Forward-only and in the portable subset of docs/dev/database.md.
--
-- The synchronisation adds and removes only keys marked with its source; the keys people add themselves
-- have no source and are never touched. Deleting the source leaves its keys to their owners.
ALTER TABLE ssh_keys ADD COLUMN auth_source_id INTEGER REFERENCES auth_sources (id) ON DELETE SET NULL;

CREATE INDEX ssh_keys_auth_source ON ssh_keys (auth_source_id, user_id);
