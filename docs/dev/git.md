# git in the server: executor, deadlines, repository cache

`cove-git` is the only crate that calls the rgit library (ADR 0002). The library is synchronous, the
server is async. This page describes the bridge (E06.1): the executor that runs library calls on a
bounded blocking pool with deadlines, the cache of open repository handles, where repositories live on
disk, and the rules for code that needs git. The design is in
[concept 02](../concept/02-architecture.md#sync-library-in-an-async-server) and
[concept 04](../concept/04-git-integration.md); the rgit pin in [rgit.md](rgit.md).

## Where repositories live

`cove_git::repo_path(repos_dir, id)` is the one function that knows the layout:

```
<data>/repos/<2 hex>/<id>.git      e.g. repos/01/1.git, repos/2c/300.git
```

The two hex digits are the low byte of the repository's database id (256 subdirectories). The path
depends on the id only, never on owner or name, so a rename never moves a directory and no user input
reaches the file system. The repository service computes the path from the id it read from the
database; nobody else builds repository paths.

## The executor

`GitExecutor` (cheap to clone, one per instance) runs every library call:

```rust
use std::time::Duration;
use cove_git::{repo_path, ExecutorOptions, GitExecutor};

let git = GitExecutor::new(ExecutorOptions::default());
let head = git
    .with_repo(id, repo_path(repos_dir, id), "head", Duration::from_secs(2), |repo, _cancel| {
        Ok(repo.head()?.id().map(|id| id.to_hex()))
    })
    .await?;
```

| Call | Does |
|---|---|
| `with_repo(id, path, op, deadline, job)` | runs `job(&rgit::Repository, &rgit::Cancel)` with the cached handle of repository `id` |
| `run(op, deadline, job)` | runs `job(&rgit::Cancel)` without a handle: creating a repository, opening one on purpose |
| `evict(id)`, `cache()` | forget a handle; the cache itself |
| `stats()` | the counters (below) |
| `close()` | refuse new calls with `GitError::Closed` (shutdown); running calls finish |

How a call runs:

1. It takes a permit of a `tokio::sync::Semaphore`. `ExecutorOptions::max_in_flight` permits exist
   (default: twice the number of processors, at least two); a call without a free permit waits.
2. With the permit it runs on tokio's blocking pool (`spawn_blocking`), never on an async worker thread.
   The permit moves into the blocking job and is given back when the library call really ends, so the
   bound holds for the work that is running, also after a caller gave up.
3. `op` (a static name such as `"log"`, `"head"`, `"init"`) and the repository id are the fields of the
   tracing span `git` that covers the call, on the async side and inside the blocking job. A `debug`
   event at the end carries `elapsed_us` and the error, if any.
4. `?` on an rgit result inside a job gives a `GitError` (`From<rgit::Error>`). A panic of the job is
   resumed in the caller (the HTTP layer turns it into a 500).

## Deadlines and cancellation

Every call has a deadline: a `Duration` (counted from the call) or an `Instant` (the deadline of the
request being answered), converted into `cove_git::Deadline`.

- **Waiting counts.** The deadline covers the wait for a permit and the run. A call whose deadline
  passes in the queue returns `GitError::DeadlineExceeded` without running.
- **Running calls are cancelled.** When the deadline passes while the job runs, the executor cancels the
  call's `rgit::Cancel` token and answers `DeadlineExceeded` at once. The library call stops at its next
  check (`log` checks before each commit it reads) and returns `rgit::Error::Cancelled`; then its permit
  is free again. Nothing is left half done: writing operations release their locks on the way out.
- **The client went away.** When the caller drops the future of a call (a closed HTTP connection, an MCP
  cancellation), the token is cancelled the same way.
- **The token only helps if it is passed.** A job hands `cancel.clone()` to every long library call
  (`LogOptions::cancel`, the options of diff, blame, grep, maintenance, ...). A library call without a
  token runs to its end after the deadline; the caller still gets its answer on time, but the permit is
  held until then. Bound such calls by their input (`max_count`, size caps) instead.

Measured with the test below: a walk over 100,000 commits with a 20 ms deadline stops after about 800
commits (debug build), and the caller has its answer after the deadline.

## The repository cache

`RepoCache` (inside the executor, `executor.cache()`) keeps open `rgit::Repository` handles by
repository id. One handle serves every thread: it is `Send + Sync`, keeps its packs mapped and its
caches warm.

- **Isolated.** Handles are opened with `rgit::OpenOptions::isolated()`: no environment variables, no
  system or user git configuration. Only the repository's own configuration applies.
- **Open once.** Concurrent first calls for the same id wait for one open and share the handle. The open
  happens inside the blocking job, under the call's permit and deadline.
- **Bounded.** `ExecutorOptions::cache_capacity` handles (default 256). Adding one more drops the least
  recently used one (a logical clock per entry; the scan over the entries runs only when a repository is
  opened, which costs far more). A dropped handle that a running call still uses lives until that call
  ends.
- **Path check.** An entry remembers the path it was opened from. A call with another path for the same
  id drops the old handle and opens the new path.
- **Failures are not cached.** A missing repository gives `GitError::NotFound` and leaves no entry, so a
  repository created later is found by the next call.
- **Changes by others are seen.** A lookup that misses an object makes the library look at the object
  directory again (as git does), so objects written through another handle are found. Loose references
  are read from disk on each lookup; the parsed `packed-refs` is reused only while the file's metadata
  is unchanged.
- **Eviction is the caller's job.** The repository service calls `evict(id)` when it deletes a
  repository (moves it to the trash), replaces its storage (restore) or moves it. Calls running at that
  moment finish with the old handle; the next call opens the path again and, if the directory is gone,
  gets `NotFound`.

## Errors

| `GitError` | When |
|---|---|
| `NotFound` | no repository at the path (missing directory or no repository in it) |
| `DeadlineExceeded` | the deadline passed while waiting for a permit or while running |
| `Cancelled` | a job's library call was cancelled for another reason than the deadline |
| `Closed` | the executor was closed, or the runtime is shutting down |
| `Library(text)` | any other library failure (`From<rgit::Error>`) |
| `Init`, `Open`, `Write`, `Reference` | failures of the synchronous `GitRepo` API |

Errors are codes for the services; the text is for logs. It may contain paths of the data directory and
is not shown to users as it is.

## Metrics

`executor.stats()` returns an `ExecutorStats` snapshot of plain atomic counters, for the Prometheus
endpoint of M09:

| Field | Meaning |
|---|---|
| `calls` | calls started |
| `in_flight`, `peak_in_flight`, `max_in_flight` | library calls running now, the most at once, the bound |
| `permit_waits` | calls that found no free permit and waited |
| `deadline_exceeded` | calls answered with `DeadlineExceeded` |
| `abandoned` | calls whose caller dropped the future (token cancelled) |
| `cache.hits`, `cache.misses`, `cache.evictions`, `cache.entries`, `cache.capacity` | the repository cache |

## How services call git

- **Only `cove-git` calls rgit.** Code outside `cove-git` does not write jobs over `rgit` types. A new git
  operation is a typed function in `cove-git` on top of `with_repo` or `run`: cove-git types in and
  out, rgit errors mapped to `GitError`. Services call those functions.
- **Every call has a deadline.** Pass the deadline of the request, or a timeout that fits the operation
  (seconds for a page, longer for maintenance jobs). There is no call without one.
- **Pass the token, bound the result.** Hand the `Cancel` to every long library call and bound what is
  read (`max_count`, keyset cursors, size caps). No unbounded history walk in a request.
- **Never block an async thread.** No library call outside the executor in async code; the synchronous
  `GitRepo` API is for code that has no runtime (start-up, tests) or runs inside a job (`run`).
- **Do not keep handles.** A job gets a reference to the handle for the length of the call. Streaming
  operations (upload-pack, receive-pack, archives) get their own path with a bounded channel in M03
  (concept 02).
- **Paths come from ids.** `repo_path(repos_dir, id)`; evict when a repository is deleted or its
  storage changes.

## Tests

`crates/cove-git/tests/executor.rs` (`cargo test -p cove-git --test executor`):

| Test | Shows |
|---|---|
| `two_hundred_parallel_reads_share_one_cached_handle` | 200 parallel reads are correct, use one handle, the repository was opened once |
| `a_deadline_cancels_a_long_walk` | a 100,000-commit history (made by `git fast-import` through the isolated `GitClient` of `cove-test`; skipped without git); a log walk with a 20 ms deadline returns `DeadlineExceeded` within 2 s, the walk itself stopped through its token, the executor serves the next call |
| `a_deleted_repository_is_evicted` | after `evict` and removing the directory the next call reports `NotFound`; a new repository at the same place is read fresh |
| `no_more_calls_in_flight_than_permits` | 32 calls with 3 permits never run more than 3 at once |
| `waiting_for_a_permit_counts_against_the_deadline` | a queued call times out without running |
| `dropping_the_call_cancels_the_library_call` | dropping the future cancels the job's token |

The unit tests in `src/cache.rs` and `src/executor.rs` cover the eviction order, path changes, failed
opens, deadlines in the past, closing and panics.
