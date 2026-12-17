-- Mirrors (E18.2, E18.3): the pull mirror of a repository (the repository is read-only for pushes and
-- follows a remote) and its push mirrors (the repository is copied to remotes). Forward-only and in the
-- portable subset of docs/dev/database.md.
CREATE TABLE pull_mirrors (
    repository_id    INTEGER NOT NULL PRIMARY KEY REFERENCES repositories (id) ON DELETE CASCADE,
    -- The remote, without credentials.
    remote_url       TEXT    NOT NULL,
    username         TEXT    NOT NULL DEFAULT '',
    -- The password or token, sealed with the instance key (`enc:v1:...`); empty: none.
    secret           TEXT    NOT NULL DEFAULT '',
    interval_seconds INTEGER NOT NULL,
    enabled          INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    -- When the next synchronisation is due; the job `mirror.tick` queues what is due.
    next_sync_at     INTEGER NOT NULL,
    last_synced_at   INTEGER,
    -- The error of the last synchronisation, without credentials; empty: it succeeded.
    last_error       TEXT    NOT NULL DEFAULT '',
    failures         INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);
CREATE INDEX pull_mirrors_due ON pull_mirrors (enabled, next_sync_at);

CREATE TABLE push_mirrors (
    id               INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    repository_id    INTEGER NOT NULL REFERENCES repositories (id) ON DELETE CASCADE,
    remote_url       TEXT    NOT NULL,
    username         TEXT    NOT NULL DEFAULT '',
    secret           TEXT    NOT NULL DEFAULT '',
    -- The key pair made for this mirror (ssh:// remotes): the private key sealed, the public key in the
    -- authorized_keys form. Empty: none.
    ssh_private_key  TEXT    NOT NULL DEFAULT '',
    ssh_public_key   TEXT    NOT NULL DEFAULT '',
    -- The host key the remote showed at the first connection (`SHA256:...`); later connections must show it.
    ssh_host_key     TEXT    NOT NULL DEFAULT '',
    sync_on_push     INTEGER NOT NULL DEFAULT 1 CHECK (sync_on_push IN (0, 1)),
    -- Set by every change of the repository's references; the push job clears it when it pushed after that time.
    dirty_since      INTEGER,
    -- 0: only after pushes (and on request).
    interval_seconds INTEGER NOT NULL DEFAULT 0,
    next_sync_at     INTEGER,
    last_synced_at   INTEGER,
    last_error       TEXT    NOT NULL DEFAULT '',
    failures         INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);
CREATE INDEX push_mirrors_by_repository ON push_mirrors (repository_id, id);
CREATE INDEX push_mirrors_due ON push_mirrors (next_sync_at);
