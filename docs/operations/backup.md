# Backup and restore

`ferabido-cove backup [FILE]` writes one `.tar.gz` of the whole instance **while it runs**: the database snapshot
(taken first with `VACUUM INTO`), the repositories, attachments, pools, the secret key and the SSH host keys.
Without `FILE` it goes to `<data_dir>/backups/ferabido-cove-backup-<time>.tar.gz`. The MCP tool `create_backup`
does the same (always into `backups/`).

Consistency: the database is saved first, then each repository with its references before its objects, so
every saved reference points to a saved object even when pushes continue. Pushes are never blocked. A backup
and a repository maintenance exclude each other; the second asks to try again.

```sh
ferabido-cove backup /mnt/nas/cove-$(date +%F).tar.gz
```

The archive holds the secret key and the host keys: protect it like the data directory. Encrypt it before it
leaves the machine.

## Restore

```sh
ferabido-cove restore /mnt/nas/cove-2026-12-16.tar.gz --data-dir /var/lib/ferabido-cove
ferabido-cove doctor
```

The target must not exist or be empty (nothing is overwritten), the server must not run on it. The archive
is validated first: unknown or escaping entries are refused. The database is written last. After a restore
run `ferabido-cove doctor`, then start the server.

## Schedule

`ferabido-cove service install --with-backup-timer` adds a systemd timer for a daily backup. Keep the archives somewhere other than
the machine, and test a restore now and then.

## PostgreSQL

A PostgreSQL build (`--features pg-store`, `database.url` set, see [dev/postgres.md](../dev/postgres.md)) keeps
the database outside the data directory. `ferabido-cove backup` cannot take it into the archive and stops with a
message that names `pg_dump`. Back the database up with the tools of PostgreSQL, at the same time as the
data directory (repositories, attachments, keys):

```
pg_dump --format=custom --file=cove.dump "$DATABASE_URL"      # restore: pg_restore --clean --dbname=...
```

If `database.schema` is set, add `--schema=<name>`. Restore the dump before starting the instance, then run
`ferabido-cove doctor`.
