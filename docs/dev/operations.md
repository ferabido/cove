# Operations (E14)

How the pieces of running an instance are built. User documentation: [docs/operations/](../operations/install.md).

## Backup (`cove_core::backup`)

`create_backup(ctx, actor, BackupTarget::{Default, File})`: administrators only. The database is copied with
`VACUUM INTO` on the writer connection (`Store::snapshot_to`), then the files. Archive: `.tar.gz`; entries
`database/ferabido-cove.db`, `VERSION`, `secret.key`, `ssh/`, `attachments/`, `pools/`, `repos/` and `MANIFEST.json`
(last; format version, schema version, counts). Inside a repository, `HEAD`, `config`, `packed-refs` and
`refs/` come before `objects/`, so a saved reference never points to a missing object. Scratch files
(`tmp_*`, `incoming-*`, `*.lock`) are skipped; a file that vanishes while read is counted as skipped.
`Ctx::operations_gate` (a mutex) keeps backup and maintenance apart; pushes are not affected.
`restore_archive(file, dest)` refuses a non-empty destination, path escapes and unknown top-level names, and
renames the database into place last. A remote caller (MCP) never names the path.

## Maintenance (`cove_git::maintenance`, `cove_core::maintenance`)

`RepoStorage::{maintain, check_integrity, object_storage_size, list_disk_repositories}` wrap the library's
`gc`, `commit_graph_write`, `fsck` and `count_objects`. The service records the size in
`repositories.git_size`, audits `MAINTENANCE_RUN`. The job `repositories.maintain` runs `run_all(Gc)` weekly
(`maintenance.repository_interval_secs`).

## Doctor (`cove_core::doctor`)

Findings carry a stable code: `database_integrity`, `repository_missing`, `repository_directory_orphan`
(repair: move to trash), `secret_key_permissions`, `data_dir_permissions`, `ssh_key_permissions`
(repair: chmod), `base_url_default`, `dead_jobs`, `no_administrator`. `has_problems()` is true for any
unrepaired warning or error; the CLI exits 1 then.

## HTTPS, health, metrics (`ferabido-cove`: `tls.rs`, `observe.rs`)

TLS is rustls (ring) in the accept loop of `http.rs`; the handshake has a 10 s timeout and runs in the
connection task. Certificates are reloaded by polling their modification time. ACME is not implemented: no
pure-Rust ACME client passes the dependency policy (`deny.toml`), and the server starts no child process.
`observe.rs` has the request counters (middleware), `/readyz` and `/metrics`. `/metrics` needs the bearer token
of `metrics.token_file`, or a direct loopback peer when no file is set.

## Service and control

`service.rs` renders the systemd unit and timer (text, unit-tested); `main.rs` has `restore` and `healthcheck`
(which does not verify certificates: it asks the local server). The admin operations `Backup`, `Doctor`,
`Maintain`, `CheckRepository` travel the control socket like the other `AdminOp`s.

## MCP tools

`cove-mcp/src/tools/operations.rs`, toolset `admin`: `get_system_overview`, `list_fixed_settings`,
`list_scheduled_tasks`, `run_scheduled_task`, `get_recent_log_entries`, `run_repository_maintenance`,
`check_repository_integrity`, `create_backup`, `run_doctor`.

## Sub-path hosting

`app::base_path(settings)` is the path of `base_url`; the routes are nested below it, `/healthz` and `/readyz`
also stay at the root.
