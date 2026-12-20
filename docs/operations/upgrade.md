# Upgrade

1. `ferabido-cove backup` (always).
2. Replace the binary (or pull the new image) and restart.

At start the server migrates the database. Before the first pending migration it copies the database file to
`<data_dir>/backups/ferabido-cove-<time>-before-<migration>.db`. A database written by a **newer** binary is
refused and left untouched: start the newer binary again, or restore. A migration that was changed after it
was released is refused, too.

3. `ferabido-cove doctor` checks the instance (database integrity, repositories against disk, permissions,
   configuration, dead jobs). `ferabido-cove doctor --repair` fixes what is safe. Exit code 1 when a warning or
   error is left.

Downgrade means restoring the backup of step 1.

## Maintenance

A weekly job (`maintenance.repository_interval_secs`, 0 turns it off) runs gc and writes the commit-graph for
every repository. By hand: `ferabido-cove maintain [--task gc|commit-graph|sizes] [owner/name]` and
`ferabido-cove admin check owner/name` (verifies every object). The MCP tools are `run_repository_maintenance` and
`check_repository_integrity`. Pushes continue during maintenance.
