# Database layer

`cove-store` is the only crate with SQL. It opens the database, applies migrations, hands out
counted executors and transactions, and holds the query functions of every table. The other crates
call those functions; they never see a connection, a pool or an SQL string.

## Stack

- **sqlx 0.9** with a **bundled SQLite** (libsqlite3-sys 0.40, SQLite 3.54.1). Features:
  `runtime-tokio`, `sqlite-bundled`, `migrate`, `macros`. Not the umbrella feature `sqlite`, which also
  switches on extension loading; not the default features (`any`, `json`).
- sqlx 0.8 was replaced on 2026-12-13: it pins libsqlite3-sys 0.30, whose bundled SQLite is older than
  3.54 (RUSTSEC-2026-0459). sqlx 0.9 needs Rust 1.94, so the workspace MSRV is 1.94.
- The compile-time checked macros (`query!`, `query_as!`) are not used: they need a database or offline
  data at build time. Use `sqlx::query`, `query_as` (with `#[derive(sqlx::FromRow)]`) and `query_scalar`.
  `sqlx::migrate!` is used to embed the migrations.
- SQL strings are `&'static str`. sqlx 0.9 refuses other strings unless they are wrapped in
  `AssertSqlSafe`; that is allowed only for identifiers taken from constants, with a comment saying so.
  Values are always bound, never formatted into SQL. Dynamic filters use `sqlx::QueryBuilder`.

## Connections

`Store::open(StoreOptions)` opens `<data>/rgit-cove.db`; `StoreOptions::in_dir(data_dir)` gives the
layout of the data directory (`rgit-cove.db`, `backups/`).

| | Writer | Readers |
|---|---|---|
| Connections | exactly 1, kept open for the life of the store | `readers` (default 4), opened on demand |
| Mode | read-write, creates a missing file | read-only (`SQLITE_OPEN_READONLY`) |
| `journal_mode` | `WAL` (a property of the file) | WAL, from the file |
| `synchronous` | `NORMAL` (safe in WAL mode, loses at most the last commits on power loss) | n/a |
| `foreign_keys` | `ON` | `ON` |
| `busy_timeout` | `busy_timeout` (default 5 s) | same |
| Waiting for a connection | `acquire_timeout` (default 30 s), then `StoreError::PoolTimeout` | same |

Why: in WAL mode readers never block the writer and the writer never blocks readers. With a single
writer connection, writes in the process are serialized by waiting for that connection, so they never
meet `SQLITE_BUSY` among themselves; the busy timeout only covers outside processes (none in normal
operation: the data directory lock keeps a second server away). A write transaction starts with
`BEGIN IMMEDIATE`, so it holds the write lock from its first statement and can never fail when it
upgrades from reading to writing. `Store::close` closes the readers, then the writer; the last
connection checkpoints the WAL.

## Reading and writing

```rust
// One read, any reader connection:
let value = meta::get(store.reader(), "instance_id").await?;

// Several reads that must agree (one snapshot, one connection):
let mut read = store.read().await?;
let repo = repos::get(&mut read, id).await?;
let branches = branches::list(&mut read, id, page).await?;
read.finish().await?; // dropping does the same

// A write transaction: commit explicitly, dropping rolls back.
let mut tx = store.write().await?;
meta::set(&mut tx, "instance_id", &new_id, Timestamp::now()).await?;
other::insert(&mut tx, ...).await?;
tx.commit().await?;
```

A command of the service layer runs its reads and writes in one `WriteTx`, keeps it short (no git work,
no network while it is open) and publishes its events after `commit` (E01.10). Queries run in the
transaction see its own uncommitted changes; readers see the last commit.

Query functions in `cove-store` follow the pattern of `src/meta.rs`:

- A function that runs one query takes `executor: impl sqlx::Executor<'e, Database = Sqlite>`; it accepts
  `store.reader()`, `&mut ReadTx` and `&mut WriteTx`.
- A function that runs several queries on one connection takes `conn: &mut C` with
  `for<'c> &'c mut C: Executor<'c, Database = Sqlite>` (works for `ReadTx` and `WriteTx`).
- A function that writes takes `tx: &mut WriteTx`.
- Functions return typed rows (`FromRow` structs, `Id`, `Timestamp`) and `StoreError`.
- Times are passed in (`now: Timestamp`), never read inside SQL, so services and tests control them.

## Query counter

Every statement issued through `Reader`, `ReadTx` or `WriteTx` is counted: once per `execute`,
`fetch_one`, `fetch_optional`, `fetch_all` or `fetch` call, whatever the number of rows. `raw_sql` with
several statements counts once. Not counted: `BEGIN`, `COMMIT`, `ROLLBACK`, and the queries of the
migration step at start. Because the executors of the store are the only way to a connection, every query
of the server is counted; do not add another way.

```rust
// Budget assertion in a test:
let (result, queries) = cove_store::count_queries(repos::service::get(&ctx, &actor, id)).await;
assert!(queries <= 5, "{queries} queries");
```

- Counting scopes are task-local: concurrent tests and concurrent calls never mix their counts.
- Scopes nest: a query counts in every enclosing scope.
- Work spawned onto another task is not counted unless it is wrapped:
  `tokio::spawn(cove_store::propagate_query_scope(work))`.
- `QueryCounter::new()` + `counter.scope(future)` give a counter that can be read while the work runs,
  for example by an HTTP middleware that reports the queries of each request.
- `Store::query_total()` counts every query of the store since it was opened (all tasks), for metrics.

## Typed ids and time

- `Id<T>`: an `INTEGER` id with a marker type, e.g. `pub enum UserMarker {}` and
  `pub type UserId = Id<UserMarker>;`. It binds and decodes as `INTEGER`, serializes as a JSON number and
  displays as its digits. An `Id<User>` cannot be used where an `Id<Repository>` is expected.
- The markers and aliases of all entities live in `cove_store::ids` (`UserId`, `TokenId`, `RepoId`, ...),
  so `cove-core` can name an id before its table exists. Add a new entity's id there.
- `Timestamp`: a UTC instant in milliseconds, stored as `INTEGER` unix milliseconds. Text and serde form is
  RFC 3339 in UTC (`2026-12-13T14:25:01.123Z`); parsing accepts offsets. `Timestamp::now()` reads the system
  clock; `to_compact_string()` gives `20261213T142501Z` for file names.

## Errors

`StoreError` maps sqlx errors to what services need:

| Variant | Cause | Usual service code |
|---|---|---|
| `NotFound` | `fetch_one` without a row | `NotFound` |
| `Conflict { message }` | unique or primary key violation | `Conflict` |
| `ForeignKey { message }` | referenced row missing or still referenced | `NotFound` or `Conflict` |
| `Constraint { message }` | `NOT NULL` or `CHECK` violation | a bug: validation belongs in the service |
| `Busy`, `PoolTimeout` | lock or connection wait timed out | internal error, may be retried |
| `Closed` | the store was closed (shutdown) | internal error |
| `Open`, `Backup`, `Migrate`, `NewerSchema` | at start only | the server does not start |
| `Database` | anything else | internal error |

The messages name tables and columns and may be logged; they are not shown to users.

## Migrations

Files in `crates/cove-store/migrations/`, named `NNNN_description.sql` (`0001_init.sql`). The number is
the version. They are embedded into the binary with `sqlx::migrate!` and applied by `Store::open`; sqlx
records them in its table `_sqlx_migrations` with a checksum.

At start, before the server accepts anything:

1. Read the applied versions. If the database has a version newer than the newest embedded one, refuse
   with `StoreError::NewerSchema` (a database from a newer rgit-cove). Nothing is changed.
2. If migrations are pending and the database is not empty, copy it with `VACUUM INTO` (a consistent
   snapshot, also with WAL) to `<data>/backups/rgit-cove-<UTC time>-before-<version>.db` and sync the copy
   to disk. A new or empty database file is not copied.
3. Apply the pending migrations in order, each in its own transaction. A failure stops the start; the
   copy is there to go back to.
4. `Store::migration_report()` tells what was applied and where the copy is, for the start-up message.

Copies are not pruned automatically.

Rules:

- **Forward only.** There are no down migrations; a mistake is fixed by the next migration.
- **Never edit a migration that has been merged.** The checksum check refuses a changed migration
  (`MigrateError::VersionMismatch`).
- One topic per migration; the comment at the top says what it is for.
- Data migrations are allowed when they are bounded; long rewrites become jobs.
- Adding a column: `ALTER TABLE ... ADD COLUMN` with a default. Changing or dropping a column needs a
  table rebuild; agree on it in the issue first.
- Test: `cargo test -p cove-store migrations` (from an empty file, re-open, copy before a pending
  migration, refusal of a newer schema). The upgrade test over the databases of earlier milestones
  follows in M09 (E14.8).

## The portable SQL subset

PostgreSQL follows in M47 with a dialect layer and migrations per dialect. Until then every query and
migration stays inside a subset that means the same in SQLite and PostgreSQL, so the port is mechanical.

Types and columns:

- Column types are `INTEGER` (64 bits), `TEXT`, `BLOB` and, rarely, `REAL` (never for money or counts).
  No other type names (`VARCHAR`, `BOOLEAN`, `DATETIME`, `JSON`).
- Booleans are `INTEGER NOT NULL` holding 0 or 1, with `CHECK (flag IN (0, 1))`; bind Rust `bool`.
  Compare explicitly: `WHERE is_private = 1`, not `WHERE is_private`.
- Timestamps are `INTEGER` unix milliseconds in UTC (`Timestamp`), set from Rust. No `CURRENT_TIMESTAMP`,
  `datetime()`, `strftime()` or `now()`.
- Columns are `NOT NULL` unless `NULL` means something. A primary key is declared `NOT NULL` too (SQLite
  would otherwise allow `NULL` in a non-integer primary key).
- Text is UTF-8. Case-insensitive names use a stored lowercase column (`lower_name`) with a unique index;
  no `COLLATE NOCASE`, no `ILIKE`.

Keys and ids:

- Ids: `id INTEGER NOT NULL PRIMARY KEY`, assigned by the database and read back with
  `INSERT ... RETURNING id`. Never use `rowid`, `last_insert_rowid()` or `WITHOUT ROWID`.
- SQLite may give the id of a deleted highest row to the next insert. Where an id leaves the database
  and reuse would be harmful (directories stored by id, ids in external systems), the table declares
  `id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT`: the one SQLite keyword allowed, because it has the
  semantics of a PostgreSQL identity column (never reused). Nothing may depend on ids being dense or
  ordered by time.
- Foreign keys are declared with `REFERENCES table (column)` and an explicit `ON DELETE` action
  (`CASCADE`, `RESTRICT` or `SET NULL`). Every foreign key column has an index.

Statements:

- Placeholders are numbered: `$1`, `$2`, ... (both dialects). A number may appear several times. No `?`,
  no `:name`.
- Upserts: `INSERT ... ON CONFLICT (columns) DO UPDATE SET c = excluded.c` or `DO NOTHING`. Never
  `INSERT OR REPLACE`, `INSERT OR IGNORE` or `REPLACE INTO`.
- `RETURNING` is allowed.
- Functions: `COALESCE`, `CASE`, `lower`, `upper`, `length`, `substr`, `abs`, `min`/`max`/`count`/`sum`,
  `||` for concatenation. Not: `IFNULL`, `IIF`, `GLOB`, `REGEXP`, `printf`/`format`, `group_concat`,
  `json_*` (JSON support is decided when it is needed).
- `NULL` tests with `IS NULL` / `IS NOT NULL` only.
- `LIKE` differs in case sensitivity between the two: use it only on lowercase columns with lowercase
  patterns, and escape `%`, `_` and `\` in user input with `ESCAPE '\'`.
- Lists use keyset pagination: `WHERE (created_at, id) < ($1, $2) ORDER BY created_at DESC, id DESC
  LIMIT $3`. Every list query has a `LIMIT`; no `OFFSET` for user-facing lists, no `count(*)` over an
  unbounded set.
- No `LIMIT` in `UPDATE` or `DELETE`, no `PRAGMA`, `ATTACH`, `STRICT` tables or other SQLite-only syntax
  in migrations and queries. Partial indexes (`CREATE INDEX ... WHERE ...`) are fine.
- Identifiers are lowercase `snake_case` and avoid reserved words (`user`, `order`, `group`), so they never
  need quotes.

The few SQLite-specific statements of the store itself (`sqlite_schema`, `VACUUM INTO`, `PRAGMA` in
tests) live in `src/migrate.rs` and tests, which get a PostgreSQL counterpart in M47.

## Known gaps

- **`access_token_repositories.repository_id` has no foreign key** (E04.2, E05.1). The table came in
  0003, before `repositories` (0004). SQLite cannot add a foreign key to an existing table without
  rebuilding it, and a rebuild was not worth it for this alone. Deleting a repository therefore leaves
  its rows in `access_token_repositories`, on purpose: a token without rows is not restricted, so
  removing the rows of a token restricted to the deleted repository only would widen it to every
  repository of its user. The rows that stay admit nothing, because repository ids are never reused
  (`AUTOINCREMENT`). A foreign key with `ON DELETE CASCADE` would have the same widening effect. Before
  rows are ever cleaned up (or a foreign key added in a rebuild), the token needs its own "restricted"
  flag, so that "restricted to nothing" stays different from "not restricted".
