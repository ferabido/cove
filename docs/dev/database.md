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

`Store::open(StoreOptions)` opens `<data>/ferabido-cove.db`; `StoreOptions::in_dir(data_dir)` gives the
layout of the data directory (`ferabido-cove.db`, `backups/`).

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
   with `StoreError::NewerSchema` (a database from a newer ferabido-cove). Nothing is changed.
2. If migrations are pending and the database is not empty, copy it with `VACUUM INTO` (a consistent
   snapshot, also with WAL) to `<data>/backups/ferabido-cove-<UTC time>-before-<version>.db` and sync the copy
   to disk. A new or empty database file is not copied.
3. Apply the pending migrations in order, each in its own transaction. A failure stops the start; the
   copy is there to go back to.
4. `Store::migration_report()` tells what was applied and where the copy is, for the start-up message.

A first start (the database file missing or empty) skips steps 1 to 3 of the normal path: `migrate::create_fresh`
runs all migrations in `<db>.new` (journal in memory, `synchronous=OFF`, no WAL: about 20 ms faster, see
`docs/perf/README.md`), puts the file into WAL mode, syncs it and renames it onto the database path. A start that
dies before the rename leaves only `<db>.new*`, which the next start deletes; the database path never holds a
half-migrated file. Result, schema and `_sqlx_migrations` are the same as the normal path.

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
  Compare explicitly: `WHERE read_only = 1`, not `WHERE read_only`.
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

## Owners: users and organizations (E05.10)

Decided for M11: an **organization is a row of `users`** with `kind = 'organization'`, as in Gitea.

- **One namespace.** `users_lower_name` (unique over `lower_name`) holds for both kinds, so a name is
  never a user and an organization at once, without regard to case, also under concurrent attempts (the
  second insert is a unique violation). Reserved names are refused for both by `users::rules::check_name`.
  `users::name_taken` checks both kinds; creating a user or an organization uses it before the insert.
- **One id space.** Every `owner_id` (repositories, redirects, transfers) stays a foreign key to
  `users(id)`; an organization's id is a `UserId`. Nothing that already points at owners changes.
- **What an organization is not.** It has the e-mail address `''` (the unique index on `lower_email` is
  partial: `WHERE kind = 'user'`), no password, `is_admin = 0`, is never an actor, never holds tokens and
  is never a collaborator. Every query of the user services (`cove_store::users`: get, find for login,
  list, search, update) filters `kind = 'user'`, so organizations do not appear there. `get_owner` and
  `get_owner_by_lower_name` read either kind (repository owners).
- **Visibility.** `users.visibility` (`public`, `limited`, `private`; `public` for every user) hides an
  organization and its repositories (Gitea's `HasOrgOrUserVisible`): limited ones from anonymous
  visitors, private ones from non-members. The repository list filter (`repos::push_visibility`) and the
  access decision (`Subject::visibility_for`) apply it; grants (collaborators, organization owners) still
  count.
- **Membership (E05.11, E05.12, `0012_teams.sql`).** Teams (`teams`, with `team_members` and
  `team_repositories`) belong to an organization; a user is a member while they are in one of its teams,
  kept as a row of `organization_members` (with `is_public`) by `cove_store::teams` and
  `cove_store::orgs` in the same transactions. The **owners team** (`role = 'owner'`, one per
  organization, made with it) replaces 0011's `organization_owners`, whose rows 0012 moved into it before
  dropping the table: owning an organization is being in its owners team. A team's access is a role
  (`read`, `write`, `admin`, `owner`) and one column per content unit (`unit_code` ... `unit_wiki`: 0
  none, 1 read, 2 write; admin and owner teams store 2), over every repository of the organization
  (`includes_all_repositories`) or those of its list. All SQL that asks "owns", "is a member" or "what do
  the teams give" goes through the macros and helpers of `cove-store/src/grants.rs` (`org_owner_sql!`,
  `org_member_sql!`, `team_cover_sql!`, `grant_columns!`, `push_grant_columns`, `push_org_owner`,
  `push_org_member`, `push_team_reads_code`), which produce the columns of `RepoGrants`
  (`collaborator_role, org_owner, org_member, team_admin, team_code, ... team_wiki`: the highest per unit
  of the teams that cover the repository) read with every repository in the same query.
- **Old names.** `owner_redirects (lower_name, owner_id)` keeps the old names of renamed organizations
  (Gitea's `user_redirect`); looking a repository up by owner name follows it, creating a user or an
  organization with that name deletes it.
- **Transfers.** `repository_transfers (repository_id, doer_id, recipient_id)`: at most one pending
  transfer per repository (the primary key); everything goes with the repository, the doer or the
  recipient through foreign keys.

## Issues (E10.1)

Migrations `0015_issues.sql` and `0016_repository_issues_unit.sql`; queries in `cove_store::issues`,
rules in `cove_core::issues` (permissions in `issues/policy.rs`).

| Table | Holds |
|---|---|
| `issue_indexes (repository_id, max_index)` | the last number given out per repository, shared by issues and pull requests (Gitea's `issue_index`); `issues::next_number` is one upsert in the creating transaction |
| `issues` | issues and pull requests (`kind`: `issue`, `pull_request`), unique `(repository_id, number)`; title, latest body, `author_id` (NULL: account gone), `is_closed`, `closed_at`, `closed_by_id`, `state_reason`, `comment_count`, `created_at`, `updated_at`, `edited_at` |
| `issue_timeline` | everything after the opening, in `(created_at, id)` order: `kind` (`comment`, `closed`, `reopened`, `title_changed`), `actor_id`, `body` (comments), `old_value`/`new_value`; a comment is an entry (`CommentId` = `TimelineId`) and is deleted with its row |
| `issue_content_versions` | earlier versions of an edited issue body (`comment_id` NULL) or comment; the first edit also stores the original |
| `repositories.issues_enabled` | the switch of the issues unit; read with every repository row (`RepoRow::issues_enabled`), off means `NotFound` for the unit in `repos/access.rs` |

**Hand-over to the second wave of M12.** Add, do not change:

- Labels, milestones, assignees, mentions, references get their own tables keyed by `issue_id`
  (`issue_labels (issue_id, label_id)`, `issue_assignees (issue_id, user_id)`, ...), each `ON DELETE
  CASCADE` from `issues`; a milestone may be a nullable column `issues.milestone_id` added with `ALTER
  TABLE ... ADD COLUMN ... REFERENCES milestones (id) ON DELETE SET NULL` and an index.
- New timeline kinds need no migration (`issue_timeline.kind` has no CHECK): add the variant to
  `cove_core::issues::TimelineEvent`, its constant in `kinds` and its arm in `entry_from_row`. An entry
  that points at a row gets a nullable column (`ALTER TABLE issue_timeline ADD COLUMN label_id INTEGER
  REFERENCES labels (id) ON DELETE SET NULL`, plus an index), read by `timeline_columns!`.
- List filters and search (E10.2) add their indexes over `issues` (for example `(repository_id, kind,
  is_closed, updated_at, id)`) in their own migration.

### Issue queries (E10.2)

Migration `0017_issue_queries.sql`; queries `cove_store::issues::{list, count_by_state}`, service
`cove_core::issues::{list_issues, count_issues}` (`issues/query.rs`, its module documentation has the
filters and cursors).

- One list query over `issues JOIN repositories JOIN users` (names of the repository and its owner come
  with each row). One repository: `i.repository_id = ?` after the access check; across repositories: the
  same `push_visibility` as the repository lists plus `issues_enabled`, so no list has a rule of its own.
- Keyset pagination on `(sort key, id)`; one index per sort and state filter
  (`issues_repository_state_{created,updated,comments}`, `issues_repository_{created,updated}`), and
  `issues_author_{updated,created}` for "my issues".
- Text search is FTS5 (migration `0019_issue_references_and_search.sql`, E10.2): `issue_search` (title, body;
  external content over `issues`) and `issue_comment_search` (external content over `issue_timeline`, only
  `comment` entries), kept in step by triggers, so every writer including bulk inserts is covered.
  `cove_store::issues::search_expression` turns the user's text into quoted prefix terms (only letters
  and digits get through, so FTS5 syntax cannot be injected). This is the one SQLite-only part of the
  schema; PostgreSQL gets a `tsvector` equivalent in M47.
- **Adding a filter** (labels, milestone, assignee, mentions, ...): add a field to `IssueFilter` and a
  condition to `push_filter` in the store, a field to `IssueQuery` (it has `Default`; JSON fields may
  be missing) and set it in `query.rs::filter`; the counters use the same function.

### Labels, milestones, assignees, mentions (E10.4 to E10.6)

Migration `0018_labels_milestones_assignees.sql`; queries in `cove_store::{labels, milestones,
issue_links}`, rules in `cove_core::issues::{labels, milestones, assignees, mentions}` (permissions:
`policy::organize`, writers of the unit).

| Table | Holds |
|---|---|
| `labels` | per repository: `name`/`lower_name` (unique), `#rrggbb` colour, description, `is_exclusive` (needs a `scope/` in the name) |
| `issue_labels (issue_id, label_id)` | labels on an issue; cascades from both sides |
| `milestones` | per repository: unique `lower_title`, description, `due_at`, `is_closed`, `closed_at`; progress and overdue are computed |
| `issues.milestone_id` | the milestone of an issue; `ON DELETE SET NULL` |
| `issue_assignees (issue_id, user_id)` | assignees (write access to the unit is checked when assigning) |
| `issue_mentions` | resolved `@name` mentions of the body (`comment_id` NULL) or a comment: only users who may read the issue |
| `issue_timeline.{label_id, milestone_id, subject_user_id}` | what entries `label_added/removed`, `milestoned/demilestoned`, `assigned/unassigned` point at (`SET NULL`); the name is also kept in `new_value` |

The list filters (`labels`, `milestone`, `no_milestone`, `assignee`, `no_assignee`, `mentioned`) are
conditions in `push_filter` and resolve names in SQL, so they cost no extra query. Filters by id for other
callers: `cove_store::{labels::push_has_label, milestones::push_in_milestone,
issue_links::push_assigned_to, issue_links::push_mentioning}` (query over `issues i`).

### References (E10.7)

Migration 0019 adds `issue_timeline.ref_issue_id` and `ref_comment_id` (both `ON DELETE CASCADE`): a
`referenced` entry lives in the timeline of the target and names the source issue and comment (NULL: the
body). Parser `issues/refs.rs` (`parse_references`, `strip_code`), rules in `issues/references.rs`
(who may create one, who sees it, edits).

### Reactions (E10.15)

Migration 0039: `issue_reactions (issue_id, comment_id, user_id, reaction, created_at)`, `comment_id` NULL for
a reaction to the issue itself; `ON DELETE CASCADE` from `issues`, `issue_timeline` (deleting a comment) and
`users`. The set of eight names is a CHECK and `cove_core::issues::Reaction`. One reaction of a kind per user
and target: two partial unique indexes (NULLs are distinct in a unique index). `cove_store::reactions`
counts per target (`counts`), lists the first users of each reaction (`users`, a `ROW_NUMBER()` window) and
what one user chose (`of_user`), so the page reads a whole conversation in three queries. Rules and events
in `cove_core::issues` (`issues/reactions.rs`); who may react is `policy::take_part`.

### Pins, locks, due dates (E10.16)

Migration 0040 adds four columns to `issues`: `pin_position` (1 to 3, NULL: not pinned; at most three per
repository is a rule of `cove_core::issues::pin_issue`, writers are serialized and no unique index is used
because shifting the positions would trip over it), `is_locked` and `lock_reason` (`off_topic`, `too_heated`,
`resolved`, `spam`, Gitea's reasons; CHECK) and `due_at`. Partial indexes `issues_pinned` and `issues_due`.
`cove_store::issue_flags` sets them and pushes the due filters (`DueFilter`: before, after, overdue at a
time, none) of `list_issues`/`count_issues`; overdue is computed (`Issue::is_overdue(now)`), never stored.
The timeline gets the kinds `pinned`, `unpinned`, `locked` (`new_value`: the reason), `unlocked` and
`due_changed` (`old_value`/`new_value`: unix milliseconds). A locked conversation refuses comments and
reactions from non-collaborators in `policy::take_part` (`conversation_locked`).

### Organization labels (E10.21)

Migration 0041 adds `org_labels` (one row per label of an organization, unique per `(organization_id,
lower_name)`), `issue_org_labels` (the labels on an issue) and `issue_timeline.org_label_id`. They are
separate tables because `labels.repository_id` is NOT NULL and SQLite cannot relax that without rebuilding
the table, which `docs/dev/database.md` (changing columns) keeps for agreement. The two kinds therefore have
separate id spaces; `LabelOrigin` and `LabelRef::Organization { organization_label }` tell them apart. A
label counts on an issue only while the issue's repository is owned by the label's organization (every
read joins `repositories`), so a transferred repository silently stops showing them. Deleting the label
or the organization cascades; timeline entries keep the name. **Name clashes** (decided as in Gitea): a
repository may have a label named like one of its organization; a plain name resolves to the repository's
label first, the organization's label is addressed by id, taking a label off by name takes whichever of the
two is on the issue, and filters by name match both. Both are listed with their origin. Managing them needs
an owner of the organization (`orgs::policy::manage`).

## Known gaps

- **`access_token_repositories.repository_id` has no foreign key** (E04.2, E05.1). The table came in
  0003, before `repositories` (0004), and SQLite cannot add a foreign key to an existing table without
  rebuilding it. Instead, `cove_core::tokens::create_token` checks that every repository exists and is
  readable by the token's owner, and deleting a repository deletes its rows from the table in the same
  unit of work (`cove_store::repos::delete`). This is safe since 0005: `access_tokens.restricted` decides
  whether a token is restricted, not the existence of rows, so a restricted token whose repositories are
  all gone admits nothing instead of everything. Any new code that removes rows of this table must keep
  the flag as it is.
