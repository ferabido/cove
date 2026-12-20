# Last-commit cache (E07.6)

A tree page shows, next to every entry of a directory, the commit that last changed it. One walk of the
history answers for all entries of a directory (`ferabido::Repository::last_commits`), but on a large
repository it takes longer than a page may. The cache keeps the answers and finishes slow ones in a job.

| Layer | Holds |
|---|---|
| `cove-git` (`last_commit.rs`) | `RepoStorage::last_commits` (the library walk with a time budget, hex ids and text names out) and `RepoStorage::dir_trees` (tree id of a directory at a commit and at its parents) |
| `cove-store` (`last_commits.rs`, migration `0060`) | the table `last_commit_cache`: get, insert, touch, total size, eviction |
| `cove-core` (`last_commits.rs`) | `last_commits_for_dir`, the job handler `run_job`, the policy and counters on the `Ctx` |
| `ferabido-cove` | settings `last_commits.*`, registration of the job `last_commits.fill` |

## The function is internal

```rust
pub async fn last_commits_for_dir(ctx: &Ctx, repo: RepoId, commit: &str, dir: &str)
    -> Result<LastCommitMap, Error>
```

It takes no `Actor` and checks no permission: the service that lists a directory (E07.1 and the pages
that use it) checks read access to the repository first and then calls it. There is **no MCP tool and no
REST endpoint** for it; an interface must not call it directly. `commit` is the full lower-case hex name
(40 or 64 digits), `dir` is `""`/`/` for the root or `a/b` (leading and trailing `/` are ignored; `.`,
`..` and empty components are `Invalid`). A directory that is not one of the commit (or a missing
repository) is `NotFound`.

The answer, `LastCommitMap`: `entries` (name and `Option<commit>` in tree order), `complete`, `source`
(`Cache`, `Reused`, `Computed`, `Partial`) and `job_queued`. A partial map has `None` for the entries the
walk did not reach; the caller shows what it has and may ask again later (the page renders a deferred
fragment, E07.15). Names are lossy UTF-8.

## Steps of a call

1. **Hit.** A row for `(repository, commit, dir)` exists: return it. No library call. The row's
   `last_used_at` is refreshed only when older than ten minutes, so reads rarely take the write lock.
2. **Reuse.** One cheap library call reads the directory's tree id at the commit and at its parents. If
   the first parent whose directory tree id equals the commit's has a cached map, that map is copied to
   the commit (a new row) and returned.
3. **Compute.** One walk with the short budget (`last_commits.quick_budget_ms`). A complete map is stored.
4. **Partial.** The budget ran out: return what was found with `complete == false` and queue the job
   `last_commits.fill` (unique per repository, commit and directory, so it exists once while pending or
   running). The job walks with `last_commits.job_budget_secs`, stores the complete map and succeeds; a
   walk that still does not finish fails the job permanently (an administrator sees it with `list_jobs`).
   A repository that was deleted meanwhile counts as success.

## Why entries are keyed by commit and reused by tree id

The key is `(repository, commit id, directory path)`, not the directory's tree id: the last commit of an
entry depends on the history, and two commits may hold the same tree with different histories. Reuse is
limited to what is provably equal: when the directory's tree id at a commit equals its id at a parent, the
commit did not touch the directory, so history simplification follows that parent and every entry's last
commit is the parent's. With several equal parents only the first counts, which is the one the walk
follows, so a copy never differs from a fresh walk. When a directory changed, nothing is copied (the
library walks all entries at once; reusing single entries would need a partial walk it does not offer).
In the common case (a push touching a few directories) every other directory of the tree page is a copy.

## Rows, size, eviction

`last_commit_cache` rows are immutable (`INSERT ... DO NOTHING`; only `last_used_at` moves) and only
complete maps are stored. `entries` is JSON text, `[["name","commit"],...]`. `size_bytes` is the length of
the text plus keys plus a fixed row overhead; the cap `last_commits.cache_bytes` (default 256 MiB)
compares with the sum of it (read from a narrow index). Every store runs in one transaction with the
eviction: the rows with the oldest `last_used_at` (then `created_at`) are deleted until the sum is within
the cap. A map larger than the cap evicts itself. `cache_bytes = 0` switches the cache and its jobs off
(every call walks with the short budget and nothing is stored). Rows go with their repository
(`ON DELETE CASCADE`); a deleted repository's job finds nothing to do.

## Settings

| Key | Default | Meaning |
|---|---|---|
| `last_commits.cache_bytes` | 268435456 | size cap; 0 = off |
| `last_commits.quick_budget_ms` | 150 | time one call may walk |
| `last_commits.job_budget_secs` | 120 | time the job may walk |

`Ctx::set_last_commit_policy` replaces them at run time (tests use it); `Ctx::last_commit_stats` returns
the counters `hits`, `reused`, `computed`, `partial`, `jobs_queued`, `jobs_completed`, `evicted_rows`.

## Tests

`crates/cove-core/src/tests/last_commits.rs` builds history through `RepoStorage::test_commit` (feature
`test-support`, no git program) and proves: a second call is a hit with zero library calls
(`ExecutorStats::calls` unchanged); a new commit copies the map of an unchanged directory with one cheap
call and walks a changed one; eviction removes the least recently used map; a partial answer queues one
job whose handler fills the entry; the rows go with the repository; invalid input; the cache switched off.

## What the library lacks

Nothing was missing. A way to walk only the entries that changed (a subset of names) would let a changed
directory reuse the parent's answers for its untouched entries; today the whole directory is walked.
