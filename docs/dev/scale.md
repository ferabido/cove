# Large instances (E14.18)

How the database-backed services behave on a large instance, how to measure it, and what was changed.
Target scale: 100,000 repositories, 1,000,000 issues, 10,000 users.

## Tools

- `cargo run --release -p cove-store --example synthetic_instance -- --dir DIR [--scale 0.1]` writes a
  deterministic synthetic instance with set-based SQL (the store crate is the only one with SQL). At full
  scale: 10,000 users, 100,000 repositories (70 % public, skewed owners), 1,000,000 issues (85 % closed, one
  repository holds 20,000), 333,000 comments, 300,000 labels, 500,000 issue labels, 100,000 stars. It takes
  about 30 s and makes a 1.5 GB database. The repositories have no git directory, so only services that
  read the database can be measured.
- `cargo run --release -p cove-core --example scale_measure -- --dir DIR --hot-repo owner/name` runs the
  list, count and search services against it through a real `Ctx`, one cold and several warm runs each,
  with the number of store queries (`count_queries`), pagination 30 to 100 pages deep, and the resident
  memory. It exits 1 when a budget is broken: median over 150 ms, more than 12 queries, or a deep page more
  than three times slower than the first.

Measured locally (32 cores, NVMe, SQLite 3.54, release build, no titan).

## Findings

| Operation (full scale) | before | after |
|---|---:|---:|
| issues, all repositories, open, first page | 255 ms | 1 ms |
| issues, all repositories, closed, first page | 1,155 ms | 0.6 ms |
| issues, all repositories, deep page | same as first | same as first |
| issues with label, all repositories | 231 ms | 1.2 ms |
| text search `crash` | 133 ms | 22 ms |
| repository and user lists, 30 to 100 pages deep | about 1 ms | unchanged |
| repository and user search | 2 to 6 ms | unchanged |
| memory after all runs | 49 MiB | 55 MiB |

1. **Fixed.** The issue lists that span all repositories had no index to lead with (every index starts with
   the repository or the author), so SQLite scanned a million issues and sorted them. Migration
   `0190_issue_global_lists.sql` adds `(kind, is_closed, created_at|updated_at, id)` and
   `(kind, created_at|updated_at, id)`. Pagination is keyset-based and stays flat with depth (all lists
   measured 30 to 100 pages deep).
2. **Open.** An exact `count_issues` across all repositories reads every matching row (about 500 ms for
   900,000 open issues). The harness gives it a 1 s budget. Remedies: cap the count (show `10000+`), or
   keep per-state counters in a table. The per-repository count (10,000 issues) takes 31 ms.
3. **Open, small.** After the new indexes the planner picks a slower plan for an author filter (0.2 ms to
   45 ms) and the search overview (22 ms to 70 ms). Running `ANALYZE` (the synthetic generator does)
   after bulk loads, and `PRAGMA optimize` on close, are the usual remedies; neither is wired for a
   long-running server yet.
4. **Not covered.** Code search (needs git directories), the web pages (they call the measured services),
   PostgreSQL (see `docs/dev/postgres.md`), and concurrent load.

Memory is bounded: the process stays near 55 MiB resident after 25 operations on a 1.5 GB database,
because results are pages of at most 100 rows and the page cache is the SQLite default.
