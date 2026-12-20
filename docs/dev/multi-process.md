# Multi-process readiness (E14.17)

## The supported topology

**One process, one data directory, one SQLite database.** That is what is supported and tested, and what
`DataDir::open` enforces with an exclusive lock on `<data>/lock`. Clustering is not a goal
(`docs/concept/07-setup-and-operations.md`).

M47 prepares the second step without taking it: *several processes on one PostgreSQL database and one
S3 bucket, each with its own data directory for local caches, the repositories on a file system they
share*. It is not supported yet: the services do not run on PostgreSQL (docs/dev/postgres.md), and the
data directory lock refuses a second process. What exists is the analysis below and one mechanism, the
invalidation relay, built and tested for the cases it covers.

What a second process needs, in order:

1. The services on PostgreSQL (docs/dev/postgres.md, the open list).
2. Repositories on a file system both processes see (git itself is safe for many processes; the caches
   of `cove-git` and the per-process locks below are not), or one process per repository set behind a
   router. The data directory lock becomes a lock per process-local directory (`cache/`, `tmp/`).
3. Objects in S3 (docs/dev/storage.md) instead of `<data>/attachments`.
4. The cases of the table below marked **relay**, **sticky** or **shared**.

## Every piece of in-memory state

Found by reading every `Mutex`, `RwLock`, `OnceLock`, atomic and channel in the non-test sources. "Local"
means that state per process is correct as it is. Names are the types in the code.

| State | Where | What a second process sees | Class |
|---|---|---|---|
| Instance settings (`require_sign_in`, limits, registration policy, ...) | `instance::Settings` in `Ctx` | A change made by A is not visible to B until B restarts | **relay** (`settings`), built |
| Instance name and public URL | `Ctx::{instance_name, base_url}` | The same, after the setup | **relay** (`identity`), built |
| Password hashing parameters, semaphore of hash jobs | `users::password::Passwords` | Parameters are read once at start; a change of cost needs a restart. The semaphore is a CPU bound: per process is right | local (restart for new cost) |
| Event bus, subscribers (webhook queueing, mail fan-out, language tracker, run tracker) | `events::EventBus`, `notifications::fanout`, `languages::LanguageTracker`, `actions::runs::RunTracker` | An event is handled by the process that caused it. Jobs it queues live in the database, so any process runs them. Subscribers that keep a *view* in memory (`RunTracker`, `LanguageTracker`) see only their own process's events | local for jobs and mail; **relay** (planned) for the trackers |
| Event tap for MCP resource notifications and feed polling | `EventBus::tap`, `mcp::feed_resources` | A client subscribed at B does not hear events caused at A; the feed itself is in `event_feed` (database) and a poll sees everything | **shared** (database) for polling; push needs the relay |
| Job runner, schedules, leases | `cove-jobs`, tables `jobs`, `job_schedules` | A job is claimed with `UPDATE jobs ... lease_owner` and a lease; the scheduler queues each task under a `unique` key. Safe for several runners | shared (database) |
| LFS action tokens | `lfs::tokens::TokenTable` | A token issued by A is unknown to B: the batch answer comes from A, the upload may land on B and fail with 401 | **sticky** routing by repository, or tokens in the database (planned) |
| MCP HTTP sessions (`Mcp-Session-Id`), client info, log level | `cove-mcp::{http,session}` | A session id is known to the process that made it | **sticky** (by `Mcp-Session-Id`) |
| Rate limiters (`ratelimit`), sign-in and registration throttles (`sessions::throttle`), SSH connection limits, mail throttle | `Ctx`, `cove-transport::ssh::limits` | Counts are per process, so the effective limit is N times the setting | local (documented: divide the limits by N) |
| Repository handle cache | `cove-git::cache::RepoCache` (LRU) | A handle keeps packs mapped; objects written by another process arrive as new packs or loose objects. Whether the library rescans on a miss is to be tested against ferabido before running two writers | local, **to verify** with ferabido |
| Last-commit cache | `last_commit_cache` (database) and counters | Rows are shared; counters are per process | shared (database) |
| Archive cache `<data>/cache/archives`, in-flight locks | `archives::` | Files are content addressed by commit and format; two processes may build the same archive once each. The lock is per process | local (benign duplication); shared if the cache directory is shared |
| Attachment gate | `attachments::Files::gate` (`RwLock`) | **Not safe:** an upload holds it shared, the orphan cleanup exclusive. Process A's cleanup does not exclude process B's upload that just stored an object whose row is not yet written | **shared** needed: a database advisory lock (planned); until then run the cleanup job on one process only |
| Operations gate (backup, restore, maintenance) | `Ctx::operations_gate` | Serializes heavy operations inside one process | run them on one process (the job is `unique`) |
| Wiki create lock | `wiki::write::CREATE` | Serializes creation of the wiki repository per process | local; the git ref update itself is atomic |
| Authentication-source caches (OIDC discovery, LDAP) | `auth_sources::Caches` | Derived data with a time to live | local |
| Markup and highlight caches | `cove-markup::cache` | Derived, deterministic | local |
| Logs buffer for the admin page | `system::LogBuffer` | Each process shows its own | local |
| Metrics counters (`observe`, `limits`, executors, `last_commits`) | atomics | Each process exposes its own; a scraper adds them up | local |
| Static data (language table, mail catalogues, parsed API description, security policy string) | `OnceLock`/`LazyLock` | Constant | local |
| Browser sessions, tokens, OAuth state, 2FA challenges, WebAuthn ceremonies | database | Shared by construction | shared (database) |

## The invalidation relay

`cove_core::invalidation`: a change of a cached shared value is announced after its commit
(`Ctx::announce`), the receiving process reloads from the database. The message is only a kind
(`settings`, `identity`, or `all`), so a lost, repeated or reordered message does no harm. The transport
is the `InvalidationRelay` trait:

- `LocalHub`: in-process, for tests of the logic (no server needed).
- `cove_store::pg::relay::PgRelay` (feature `postgres`): `NOTIFY`/`LISTEN` on a channel per schema; a
  process does not hear itself; a lost listening connection is replaced and delivers `all`, because
  notifications may have been missed. `ferabido_cove::database::PgInvalidationRelay` adapts it to the trait.

Covered cases (changed in one process, seen in the other without a restart): the instance settings, the
registration policy, the instance name and the public URL (a URL from the configuration is not replaced
by the stored one).

Tests:

- `cove-core` `tests::invalidation`: two contexts on one database, a `LocalHub` between them: settings,
  registration policy, setup identity, the pinned URL, no relay. Runs in the normal suite.
- `cove-store` `tests::postgres::relay` (opt-in, `scripts/test-postgres.sh`): two connections hear each
  other and not themselves; schemas are separate channels; a terminated listener ends in `all` and works
  afterwards; **two processes**: the test starts its own binary as a listening child, announces, and the
  child reports what it heard.

Not covered yet, in the order they matter: LFS tokens and MCP sessions (sticky routing or database
rows), the attachment gate (advisory lock), the run and language trackers and the event tap (relay
messages of kind `event`), and the repository handle cache against writes by another process.
