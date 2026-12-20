# git in the server: executor, deadlines, repository cache, storage

`cove-git` is the only crate that calls the ferabido library (ADR 0002). The library is synchronous, the
server is async. This page describes the bridge (E06.1): the executor that runs library calls on a
bounded blocking pool with deadlines, the cache of open repository handles, where repositories live on
disk and how they are created and deleted (E05.1), and the rules for code that needs git. The design is in
[concept 02](../concept/02-architecture.md#sync-library-in-an-async-server) and
[concept 04](../concept/04-git-integration.md); the ferabido pin in [ferabido.md](ferabido.md).

## Where repositories live

`cove_git::repo_path(repos_dir, id)` is the one function that knows the layout:

```
<data>/repos/<2 hex>/<id>.git      e.g. repos/01/1.git, repos/2c/300.git
```

The two hex digits are the low byte of the repository's database id (256 subdirectories). The path
depends on the id only, never on owner or name, so a rename never moves a directory and no user input
reaches the file system. Only `cove-git` builds repository paths: `RepoStorage` takes ids, and paths
never leave the crate.

The wiki of a repository (E17.1) lives next to it in the same directory as `<id>.wiki.git`; its key is
`RepoKey::wiki(id)` (the negated id), so all typed operations below work on it ([wiki.md](wiki.md)).
`RepoStorage::init_if_missing` creates a repository only when nothing is at its place.

## Repository storage: the typed operations

`RepoStorage` (cheap to clone, one per instance, built in `crates/ferabido-cove/src/app.rs` from the data
directory's `repos/` and `trash/` and the instance's executor, handed to the services through `Ctx`)
is what services call. Every operation takes a repository id and a deadline and runs on the executor:

| Call | Does |
|---|---|
| `init(id, InitRepository { object_format, default_branch }, deadline)` | creates an empty bare repository (SHA-1 or SHA-256, `files` reference format, `HEAD` at the branch), opened isolated; a leftover directory at the place (a crash between creating and committing) is moved to the trash first |
| `facts(id, deadline) -> RepoFacts` | `empty` (no references), `head_branch`, `size_bytes` (loose objects and packs), `object_format` |
| `read_default_branch_files(id, ReadFiles, deadline) -> DefaultBranchFiles` | reads single files and the direct file entries of directories from the tip of `HEAD` (no work tree, bounded: `max_file_bytes`, `max_dir_entries`; links, submodules and big files are skipped; a repository without commits has no files). Used for the issue templates (E10.14). Built from the library's `head`, `rev_parse`, `find_commit`, `find_tree` and `blob_reader`: nothing was missing. |
| `set_default_branch(id, branch, deadline)` | points `HEAD` at `refs/heads/<branch>`; in a repository with references the branch must exist (`GitError::NoSuchBranch`) |
| `last_commits(id, commit, dir, time_budget, deadline) -> Option<LastCommits>` and `dir_trees(id, commit, dir, deadline) -> Option<DirTrees>` | the last commit of every entry of a directory (with a time budget; `complete == false` when it ran out) and the directory's tree id at a commit and its parents; `None`: not a directory of the commit. Used by the last-commit cache, `docs/dev/code-cache.md` (E07.6). |
| `trash(id, deleted_at, deadline) -> Option<TrashEntry>` | evicts the cached handle and moves the directory to the trash (`None`: there was none) |
| `restore(id, entry, deadline)` | moves a trashed directory back (a failed commit after `trash`) |
| `purge_trash(older_than, deadline) -> PurgeReport` | removes the entries deleted before `older_than`; counts removed, kept and failed |
| `exists(id)`, `repos_dir()`, `trash_dir()`, `executor()` | for tests and wiring |

The trash is a directory, not a table:

```
<data>/trash/<unix ms of the deletion>-<id>.git      e.g. trash/1767225600000-42.git
```

The name carries the time of the deletion, so `purge_trash` needs no database; the same id trashed twice
in the same millisecond gets a suffix (`-1`, `-2`). Entries whose name does not parse are kept and
logged. The grace period is the instance setting `repository_trash_days` (default 7); the repository
service's `purge_trash` turns it into the cut-off, the job queue (M06) calls it.

`GitExecutor::with_repo` and `run` take closures over `ferabido` types, so they are private to `cove-git`
(`pub(crate)`): no code outside the crate can reach the library through them. `cove-core` names no ferabido
path at all (`crates/cove-test/tests/architecture.rs`, `cove_core_calls_no_ferabido`).

## The executor

`GitExecutor` (cheap to clone, one per instance) runs every library call. Inside `cove-git` a typed
operation looks like this:

```rust
// crates/cove-git/src/storage.rs (crate-private API)
let head_branch = self
    .git
    .with_repo(key, self.path(key), "facts", deadline, |repo, _cancel| {
        Ok(repo.head()?.shorthand().map(|name| name.to_string()))
    })
    .await?;
```

| Call | Does |
|---|---|
| `with_repo(id, path, op, deadline, job)` (crate-private) | runs `job(&ferabido::Repository, &ferabido::Cancel)` with the cached handle of repository `id` |
| `run(op, deadline, job)` (crate-private) | runs `job(&ferabido::Cancel)` without a handle: creating a repository, opening one on purpose |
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
4. `?` on an ferabido result inside a job gives a `GitError` (`From<ferabido::Error>`). A panic of the job is
   resumed in the caller (the HTTP layer turns it into a 500).

## Deadlines and cancellation

Every call has a deadline: a `Duration` (counted from the call) or an `Instant` (the deadline of the
request being answered), converted into `cove_git::Deadline`.

- **Waiting counts.** The deadline covers the wait for a permit and the run. A call whose deadline
  passes in the queue returns `GitError::DeadlineExceeded` without running.
- **Running calls are cancelled.** When the deadline passes while the job runs, the executor cancels the
  call's `ferabido::Cancel` token and answers `DeadlineExceeded` at once. The library call stops at its next
  check (`log` checks before each commit it reads) and returns `ferabido::Error::Cancelled`; then its permit
  is free again. Nothing is left half done: writing operations release their locks on the way out.
- **The client went away.** When the caller drops the future of a call (a closed HTTP connection, an MCP
  cancellation), the token is cancelled the same way.
- **The token only helps if it is passed.** A job hands `cancel.clone()` to every long library call
  (`LogOptions::cancel`, the options of diff, blame, grep, maintenance, ...). A library call without a
  token runs to its end after the deadline; the caller still gets its answer on time, but the permit is
  held until then. Bound such calls by their input (`max_count`, size caps) instead.

The test `a_deadline_cancels_a_running_walk` (below) shows that the token reaches a running walk and the
caller has its answer at the deadline.

## The repository cache

`RepoCache` (inside the executor, `executor.cache()`) keeps open `ferabido::Repository` handles by
repository id. One handle serves every thread: it is `Send + Sync`, keeps its packs mapped and its
caches warm.

- **Isolated.** Handles are opened with `ferabido::OpenOptions::isolated()`: no environment variables, no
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
| `NoSuchBranch` | `set_default_branch` names a branch that does not exist in a repository with references |
| `Library(text)` | any other library failure (`From<ferabido::Error>`) |
| `Init`, `Open`, `Write`, `Reference` | failures of the synchronous `GitRepo` API (`Reference` also: an invalid branch name for `HEAD`) |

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

- **Only `cove-git` calls ferabido.** Code outside `cove-git` cannot write jobs over `ferabido` types (`with_repo`
  and `run` are crate-private). A new git operation is a typed function in `cove-git` (on `RepoStorage`
  or next to it) on top of `with_repo` or `run`: cove-git types in and out, ferabido errors mapped to
  `GitError`. Services call those functions.
- **Every call has a deadline.** Pass the deadline of the request, or a timeout that fits the operation
  (seconds for a page, longer for maintenance jobs). There is no call without one.
- **Pass the token, bound the result.** Hand the `Cancel` to every long library call and bound what is
  read (`max_count`, keyset cursors, size caps). No unbounded history walk in a request.
- **Never block an async thread.** No library call outside the executor in async code; the synchronous
  `GitRepo` API is for code that has no runtime (start-up, tests) or runs inside a job (`run`).
- **Do not keep handles.** A job gets a reference to the handle for the length of the call. Streaming
  operations (upload-pack, receive-pack, archives) get their own path with a bounded channel in M03
  (concept 02).
- **Paths come from ids.** `repo_path(repos_dir, id)`, inside `cove-git`; `RepoStorage::trash` and
  `restore` evict the cached handle themselves.

## Tests

Since `with_repo` and `run` are crate-private, the executor tests are unit tests in
`crates/cove-git/src/tests.rs` (`cargo test -p cove-git --lib`). They start no programs: histories are
written with the library's own commit API.

| Test | Shows |
|---|---|
| `two_hundred_parallel_reads_share_one_cached_handle` | 200 parallel reads are correct, use one handle, the repository was opened once |
| `a_deadline_cancels_a_running_walk` | a log walk that waits after its first commit until its token is cancelled; with a 50 ms deadline the caller gets `DeadlineExceeded` within 2 s, the walk stopped through its token after one commit, the permit is back |
| `a_deleted_repository_is_evicted` | after `evict` and removing the directory the next call reports `NotFound`; a new repository at the same place is read fresh |
| `no_more_calls_in_flight_than_permits` | 32 calls with 3 permits never run more than 3 at once |
| `waiting_for_a_permit_counts_against_the_deadline` | a queued call times out without running |
| `dropping_the_call_cancels_the_library_call` | dropping the future cancels the job's token |
| `storage::init_creates_an_empty_bare_repository_at_the_place_of_its_id` and the other `storage::` tests | creating (SHA-1, SHA-256), a leftover directory, `HEAD` in empty and filled repositories, trash, restore, purge by age, two deletions in the same millisecond, a missing trash directory |

`crates/cove-git/tests/storage.rs` (`cargo test -p cove-git --test storage`) reads the facts of a
repository made by the git program (through the isolated `GitClient` of `cove-test`; skipped without git)
and checks with git that `set_default_branch` moved `HEAD`.

The unit tests in `src/cache.rs` and `src/executor.rs` cover the eviction order, path changes, failed
opens, deadlines in the past, closing and panics.

## The serving lane (fetch over HTTP, E06.2)

`GET /{owner}/{repo}[.git]/info/refs?service=git-upload-pack` and `POST .../git-upload-pack` run
`ferabido::serve::upload_pack` on the **serving lane** of the executor (`crates/cove-git/src/serve.rs`). The
layers: `cove-transport::smart_http` (HTTP only; access through `cove-transport::auth`, E06.4) calls
`cove_core::git_http::upload_pack(ctx, &access, request)`, which calls `RepoStorage::upload_pack(id,
UploadRequest, deadline)`. The API has no ferabido types.

- **Own bound.** The lane has a semaphore of its own, `git.max_concurrent_packs` (0 = number of processors),
  separate from `max_in_flight`, so big clones cannot starve short calls. A request waits for a permit up
  to a minute (and never past its deadline); then it is answered with 503 and `Retry-After`
  (`GitError::Busy`).
- **Blocking thread, bounded channels.** The job runs on tokio's blocking pool. The request body reaches
  it through a bounded channel (4 chunks) and a blocking `Read` (gzip is decoded there; a decoded request
  over 64 MiB is refused); the output goes through a `Write` that collects 32 KiB chunks into a bounded
  channel (4 chunks) that is the HTTP response body. A slow client therefore slows pack generation;
  memory is flat. The first chunk is awaited before the response is returned, so an error before any
  output is a real status code; later errors end the body with an error (the connection is cut).
- **One `Cancel` per request**, fired when the deadline passes (`FETCH_TIMEOUT`, or the request's
  deadline if earlier), when the response body is dropped (client disconnect) and when a write fails.
- **Panic isolation.** The job runs inside `catch_unwind`; a panic is logged (`error`), counted
  (`ServeStats::panics`), ends only that request and frees the permit.
- **Policy.** Handles are opened with `uploadpack.allowFilter=true` (partial clones). Protocol v0, v1
  and v2 follow the `Git-Protocol` header. `# service=git-upload-pack` is added for v0/v1 advertisements.
- Compression middleware skips `application/x-git-*` responses.

Tests: unit tests in `serve.rs` (panic, cancellation frees the permit, deadline, bound, back-pressure,
oversized request) and `crates/cove-test/tests/git_http_fetch.rs` (git client: clone with v0/v1/v2, fetch,
shallow, partial, token over Basic auth, headers).

## Push over HTTP and the receive hooks (E06.3, E06.5)

`GET .../info/refs?service=git-receive-pack` and `POST .../git-receive-pack` run
`ferabido::serve::receive_pack` on the same serving lane as fetches (`RepoStorage::receive_pack`,
`cove_core::git_http::receive_pack`): same semaphore, `catch_unwind`, `Cancel` on deadline, client
disconnect and write failure, bounded channels, no-cache headers. The service header is always written
(clients never ask for protocol v2 when pushing). Access (`GitNeed::Push`) is decided by E06.4 first.

- **Quarantine** is the library's: the pack goes to a temporary object directory and is moved in only after
  the checks and `pre_receive` accepted; a refused or cancelled push leaves nothing. A push is not an
  error of the call: refusals are the protocol's own report (`ng`, `remote: ...` on the sideband).
- **Size limit.** `git.max_push_bytes` (default 2 GiB, 0 = none) becomes `receive.maxInputSize` on every
  handle the executor opens (so a change needs a restart); the client reads
  `remote: fatal: pack exceeds maximum allowed size (...)`. The request body is also capped at the limit
  plus 8 MiB (`serve_limited`).
- **Instance limits (E14.14).** `pre_receive` also enforces the limits of `cove_core::limits` (settings
  `max_repository_size_mb`, `max_push_file_size_mb`, and the per-repository `size_limit_mb`): a push is refused
  with a message when the repository is already over its size limit (measured size at the last push, so one
  push may cross the line; a push that only deletes references always passes), or when it adds a blob over the
  file limit. New blobs are those of the quarantine (`PushContext::new_blobs_larger_than`: every object the push
  can see that the repository does not have yet, filtered by size from the header; a limit of 0 skips the scan).
- **Policy on open:** `receive.advertisePushOptions=true` (push options reach the hooks and the event).
- **Concurrency.** Pushes to one reference are serialised by the library's reference transactions: one
  wins, the others are told `failed to update ref`.
- **Not served** (library limits): `updateInstead`, push certificates, `receive.autogc`,
  reflog entries (pushes are events).

### AGit and `refs/for/*` (E02.15, issue #365)

`git push origin HEAD:refs/for/main` opens or updates a pull request without creating a branch. The pinned ferabido
revision (`8c374387`, ferabido PR #995) serves `proc-receive` in the in-process receive-pack:
`ReceiveHooks::has_proc_receive` / `proc_receive`, answered per command with `ProcReceiveOutcome::{Ok, Ng,
FallThrough}`. `cove-git` sets `receive.procReceiveRefs=refs/for` on every handle it opens and adapts the callback
to `PushHooks::{has_proc_receive, proc_receive}` (`ProcOutcome::{Handled, Refused, FallThrough}`, no ferabido types);
`cove-core` implements it in `git_receive::ReceiveHooks` and the service lives in `pulls/agit.rs`. HTTP and SSH use
the same receive-pack, so both work. `proc_receive` runs after `pre_receive` accepted (write access, limits, locks,
push rules) and after the objects were stored; the library never stores a reference named `refs/for/...`.

- **Command.** `refs/for/<target>` or `refs/for/<target>/<topic>` (the longest existing branch name is the target)
  and the push options `topic=`, `title=`, `description=`, `force-push` (or `force-push=true`) as Gitea has them.
  Without any topic the first 8 characters of the commit id are the topic, so such a push always opens a new pull
  request; with a topic the same topic updates the pull request.
- **Identity.** One open pull request per (pusher, target branch, topic): the head name is stored as
  `<user>/<topic>`. Closed or merged pull requests are not updated; the topic opens a new one.
- **Storage.** Migration `0197` adds `pull_requests.flow` (0 branch, 1 AGit, as Gitea's `PullRequestFlow`). An AGit
  row has `flow = 1`, no head repository and the head name `<user>/<topic>`; every query that matches head branch
  names (tracking, hints, duplicates) only looks at `flow = 0`, so a real branch of the same name never captures it.
  The head tip is the stored one and lives in `refs/pull/<n>/head`; `track::head_tip` never reads a branch for it.
  Base moves are tracked; merging, reviews, checks and mergeability work as for others. Services that need a head
  branch (update branch, resolve conflicts, delete head branch) refuse it through `PullRequest::head_is_elsewhere`.
  `PullRequest.flow` (`PullFlow::{Branch, Agit}`) is a field of the core type only. The MCP tool list is at its
  token budget (44972 of 45000, `docs/mcp/cost.md`), so the pull view has no `flow` property; an AGit pull request
  shows there with its `<user>/<topic>` head name, no `head_repository`, and `reference` as its head. The REST pull
  object has no `flow` either: the Gitea description the contract test checks does not declare it (it rejects extra
  properties). The web page shows no branch link for it.
- **Create.** Same checks and events as `create_pull_request` (`create::describe` and `open_prepared` are shared):
  title and body from the options, else from the commits; `no_changes` and `no_merge_base` are refused.
- **Update.** Moves `refs/pull/<n>/head`, records `PullPushed` / `PullForcePushed`, publishes
  `PullRequestHeadMoved` and queues the mergeability check (`track::sync_one_with`). A head that does not descend
  from the old one needs `force-push`; the same commit again is answered "up to date". `title` and `description`
  update the pull request when given.
- **Answer.** `ok refs/for/main` with `option refname refs/pull/<n>/head` (old/new id, forced), and
  `remote: Created|Updated pull request #<n>: <url>` lines. A refusal (`ng`) names the reason: target branch missing,
  delete of a `refs/for` ref, no permission, `force-push` needed, nothing new.
- **Who may.** The pusher must pass the write check of `pre_receive` (so a read-only user cannot use it: they fork and
  propose) and `policy::participate` of the pull requests unit: the unit is on, the repository not archived, a token
  has the write scope of the repository category (pull requests belong to it), the actor is a user (deploy keys are refused). The protection rules of the target branch do not
  apply (nothing is pushed to it; merging applies them). Gitea also lets read-only users in; here that would need a
  second, narrower write path in the transports and is not offered.

Tests: `crates/cove-test/tests/agit.rs` (real git client over HTTP and SSH: create, update, up-to-date, force-push,
topic in the name, refused cases, permissions, merge, no `refs/for/*` stored).

### Hooks (`cove_git::receive::PushHooks`, `cove_core::git_receive`)

`PushHooks` has no ferabido types (`RefUpdate { name, old, new }` with `None` for absent ids, `PushContext`
with the push options and `message`). `cove-core` implements it per request. The callbacks are
synchronous on the blocking thread of the lane; async work uses `Handle::block_on` there with a time limit.

- `pre_receive`: write access is decided again (repository gone, archived, access lost) and refused with
  a message. Applies the protection rules of [protection.md](protection.md) per update (a force push is detected with
  `PushContext::is_ancestor`, which uses the quarantined objects via `ferabido-ingest`).
- `post_receive`: records size, emptiness and push time (`repositories.pushed_at`, migration 0034); on a
  first push whose branches do not contain an unborn `HEAD` branch, sets `HEAD` to the configured default
  branch if pushed, else the first pushed branch; publishes `repository.pushed` (`refs` with old/new ids,
  `default_branch` if set, `push_options`); prints `remote: repository: <url>`.

Tests: `crates/cove-test/tests/git_http_push.rs` (the harness has `EventLog` to assert on events; the
"access lost while the push runs" test sends a hand-made request and changes the world in between).

## The SSH server (E06.7)

`cove_transport::ssh`: a `russh` 0.66 server inside the process (Apache-2.0; crypto backend `ring`, which
rustls already brings, no aws-lc-rs and no OpenSSL; features `ring`, `cipher-aes-gcm`, `key-rsa`). Settings
`ssh.*` (see `docs/config.md`); `ssh.enabled` switches it off, `ssh.listen` is `0.0.0.0:2222` by default.
Git over SSH is E06.9 (below), the key service E06.8, URLs and the advertised host E06.10.

- **Host keys**: `<data>/ssh/ssh_host_ed25519_key` (always) and `ssh_host_rsa_key` (`ssh.rsa_host_key`),
  OpenSSH format, created on the first start (temporary file, mode 0600, rename), `.pub` next to them. A
  private key readable by group or others stops the start with the path and the fix. The fingerprints are
  logged at start (`Instance::ssh_host_key_fingerprints`).
- **Algorithms**: kex `curve25519-sha256` (and the `@libssh.org` alias); ciphers `chacha20-poly1305`,
  `aes256-gcm`, `aes128-gcm`; host keys `ssh-ed25519`, `rsa-sha2-512/256`; MAC `hmac-sha2-*-etm` only (no AEAD
  cipher needs one); no compression; no SHA-1 (an `ssh-rsa` signature is refused), no DH groups, no CBC/CTR.
  Client keys: Ed25519, RSA (`rsa-sha2-*`) and ECDSA (nistp256/384/521; russh is built with `key-ecdsa`, which
  brings `crypto-bigint` 0.7 only, so `cargo deny` stays clean and the MSRV is unchanged). Security keys
  (`sk-...@openssh.com`) are accepted by the key service but russh has no such algorithm: an offer of one is
  refused like an unknown key and the server is unaffected (tested with a hand-built key line, the real thing
  needs hardware; a client with such a key falls back to its other keys).
- **Authentication**: public key only; the server asks `SshAuthenticator::authenticate_key(&KeyOffer)` (the
  login name, algorithm, `SHA256:` fingerprint, the OpenSSH public key line, the client address) when the key is
  offered and again after the signature is verified. `Some(SshIdentity { actor, name })` accepts. Password,
  keyboard-interactive and `none` answer the list `publickey`. The login name (`git@host`) is not an account.
  `ferabido-cove` wires `cove_transport::ssh::KeyService` (see "Git over SSH" below). `KeyOffer::verified` tells the
  two calls apart.
- **Sessions**: no shell, no pty allocation. A shell request gets `Hi <name>! You've successfully
  authenticated, but ferabido-cove does not provide shell access.` and exit status 0 (a pty request is accepted so
  that `ssh -tt` works; the greeting then ends in `\r\n`). `env` requests: only `GIT_PROTOCOL` (printable ASCII,
  at most 256 bytes), kept per channel; all else is refused. Subsystems, X11, agent, port forwarding: refused.
- **Commands**: `exec` requests go to `SshExecHandler::exec(ExecRequest, &mut ExecChannel) -> u32` (the exit
  status). `ExecRequest` has the `identity` (actor and name), the key `fingerprint`, `login`, `remote`, the raw
  `command` (UTF-8, at most 16 KiB; parsing and quoting belong to the handler) and `git_protocol`.
  `ExecChannel` gives `stdin()` (`AsyncRead`), `stdout()` and `stderr()` (`AsyncWrite`); the server sends exit
  status, EOF and close after the return. The default `RefuseExec` writes a message to standard error and exits
  with 1. A write error means the client is gone: return. `ExecChannel::closed()` completes when the client closes
  the channel or the connection, or the server shuts down.
- **Limits**: `ssh.max_connections`, `ssh.max_connections_per_address` (IPv6 per /64; an excess connection is
  closed before the banner), `ssh.auth_timeout_secs` (from connect, including the version exchange),
  `ssh.idle_timeout_secs`, `ssh.max_auth_attempts` per connection, 10 channels per connection. A refused login
  is answered after at least one second. Unread channel data is drained until a command takes the channel
  over, so a client cannot stall its own connection's loop.
- **Shutdown**: `SshServer::shutdown` first cancels every running command (`ExecChannel::closed`), stops accepting,
  tells open connections to disconnect and cuts what is left after `http.shutdown_grace_secs`. `Instance::shutdown` calls it first.

Tests: `crates/cove-transport/tests/ssh.rs` with the OpenSSH client; the harness has `SshClient` (isolated
`ssh`/`ssh-keygen`: `-F /dev/null`, known hosts and `HOME` in a temporary directory), `StaticKeys` (the
key lookup of a test), `EchoExec`, `TestServerBuilder::ssh_authenticator/ssh_exec` and `TestServer::ssh_addr`.
The harness starts SSH on `127.0.0.1:0`; unit tests of `ferabido-cove` that build `Settings` themselves switch it
off.

## Git over SSH (E06.9)

`cove_transport::ssh::{KeyService, GitOverSsh}` are thin adapters; the decisions are in `cove_core::git_ssh`
(and `git_auth`, so SSH and HTTP never differ) and the work is done by the serving lane through
`cove_core::git_http`.

- **Keys.** `git_ssh::login(ctx, fingerprint, verified, client)`: an offer is answered by "known" (a user key
  of an active owner, `ssh_keys::is_known_fingerprint`, or a deploy key), after the signature
  `ssh_keys::authenticate_fingerprint` (user key, the actor of its owner) or
  `ssh_keys::authenticate_deploy_fingerprint` (deploy key, E05.7: `Actor::DeployKey`, bound to one repository)
  records the use. The greeting of a deploy key is `Hi deploy key <title>!`.
- **Sign-in throttle.** A refused offer or signature is **not** a failure: agents offer many keys one after the
  other, and an offer proves nothing (before E06.11 each refused offer counted, so a client with many keys used
  up the allowance). The SSH server tells the key service when a connection ended
  (`SshAuthenticator::connection_ended`, then `git_ssh::connection_ended`): a connection that offered or
  presented a key and never signed in is **one** failure for the client address (`auth.sign_in`, `failed`,
  `reason = no_key_accepted`, the client address on the entry, the key not), counted in the same throttle as
  git tokens over HTTP (the first 5 failures of an address are free, then 2 s, 4 s, ... up to 15 min). While an
  address is blocked its offers are refused without a lookup (`blocked` entries). Connections that only
  connect, and those that sign in, count for nothing.
- **Commands.** `git_ssh::parse_command` reads `git-upload-pack '<path>'`, `git-receive-pack '<path>'` and the
  `git upload-pack` spelling. Quoting is the shell's for what git produces (single quotes, `'\''`, backslash);
  double quotes, `$`, backticks, `;` `|` `&` and control characters refuse the line. The path is `owner/repo`
  with an optional leading `/` and trailing `.git`, in the characters of repository names; `..`, `~user`,
  absolute paths, a third segment, options and extra arguments are refused (`only ... can be run`, `the
  repository must be given as owner/repository`). `git-upload-archive` answers that it is not supported
  (E15.3). Every refusal is a message on standard error and exit status 1.
- **Access.** `git_ssh::authorize` calls `git_auth::authorize` with the key's actor (the owner of a user key, the
  deploy key actor; never anonymous): `NotFound` (private or missing: "repository not found"), `Forbidden` ("you
  do not have write access"; a read-only deploy key: "this deploy key is read-only, you do not have write
  access"), `Conflict` (archived).
- **Serving.** `UploadRequest::stateful` (`UploadKind::Stateful`) runs the library in its stateful mode
  (`stateless_rpc = false`, advertisement included, no `# service=` line); protocol v2 comes from the
  `GIT_PROTOCOL` environment request (`Protocol::from_git_protocol`). Fetch and push use `git_http::upload_pack`
  and `receive_pack`, so the semaphore, limits (`git.max_push_bytes`), receive hooks (quarantine, `HEAD` on the
  first push, `repository.pushed`) and the `repository: <url>` line are the same as over HTTP. The client's
  standard input goes through a bounded queue into the lane's body channel, the output is written to the
  channel as it is produced (back-pressure both ways).
- **Cancellation.** The response stream is dropped (this cancels the library) when a write to the channel
  fails, when `ExecChannel::closed()` fires (channel or connection closed, server shutdown), and when the
  job ends. The lane's blocking reader reports a cancelled request as `ConnectionAborted`, not `Interrupted`
  (a standard `read_exact` retries that kind forever, which kept a blocking thread spinning).

Tests: `crates/cove-test/tests/git_ssh.rs` (git and ferabido clients through `SshClient::git_ssh_command`, protocol v2,
first push, collaborator and other-user cases, path tricks, failed login in the security log, shutdown, ECDSA keys,
an offered security key); unit tests of the parser in `git_ssh.rs`; the compatibility matrix over SSH is
`git_ssh_compat.rs` (see `docs/dev/testing.md`), deploy keys `git_ssh_deploy.rs` (`docs/dev/ssh-keys.md`).

## SSH URLs, settings and port 22 (E06.10)

`Repository::clone_urls.ssh` (service, MCP output `clone_url_ssh`) comes from `cove_core::ssh_url`: the
wiring tells the context where SSH is reachable (`Ctx::set_ssh_advertisement`, done after the server is bound;
nothing when `ssh.enabled` is off, then the URL is empty). Port 22 gives the scp-like
`git@host:owner/repo.git`, any other port `ssh://git@host:port/owner/repo.git`; an IPv6 host always uses the
`ssh://` form. Settings:

- `ssh.advertised_host`: the host shown; empty takes the host of the instance URL (`base_url`, also the one
  the setup stored).
- `ssh.advertised_port`: the port shown; 0 takes the port of `ssh.listen` (the bound one).

Both only change what is displayed; the server listens where `ssh.listen` says.

### Serving port 22

The built-in server defaults to port 2222 so it does not meet the host's `sshd`. To offer port 22 to users
without changing `sshd`, pick one:

1. **A second address.** Give the machine another IP (or use another host name) for git, forward its port 22
   to the server's port (`iptables`/`nftables` `dnat`, a router or load balancer rule, or a container
   `-p 22:2222`), and set `ssh.advertised_host` to that name and `ssh.advertised_port = 22`.
2. **Port forwarding on the same address** when `sshd` listens elsewhere or not at all: forward 22 to 2222 and set
   `ssh.advertised_port = 22`.
3. **Bind port 22 directly**: `ssh.listen = "0.0.0.0:22"` (only when `sshd` does not use it). A non-root process
   may do this with the capability `CAP_NET_BIND_SERVICE`: `setcap cap_net_bind_service=+ep` on the binary, or
   in a systemd unit `AmbientCapabilities=CAP_NET_BIND_SERVICE`; or with a systemd socket unit (the server then
   needs socket activation, not built in yet), so prefer the first two on most hosts.

Nothing here changes the system's `sshd`. Serving behind the system's `sshd` (E06.12) is a later milestone.

## Writing

Writing code (commits, patches, branches, tags, the first commit) is in `cove-git`'s `write` module and
`cove-core`'s `code_write` services: see [code-write.md](code-write.md).

## Signatures (E20)

Reading the raw signature and signed payload of commits and tags, and signing new commits, are in
`cove-git`'s `signature` module; the keys, the verification and the rules are in
[signing.md](signing.md).

## Forks (E05.15)

`RepoStorage` also manages the object pools of fork networks (`pools/<network>.git`): `pool_take_in`,
`create_fork` (a clone borrowing from the pool), `remove_pool`, `import_branch` (objects of a branch of another
repository, no reference) and `fast_forward_from`. Transfers between repositories run through an `ferabido::Connector`
that serves the source in-process, so no `git-upload-pack` child process is started. See `forks.md`.

## Maintenance

`RepoStorage::maintain(repo, MaintenanceTask)`, `check_integrity` and `object_storage_size` (E14.9, `maintenance.rs`) run gc, commit-graph, fsck and size counting through the library. They run on the executor like every git operation, honour the deadline and cancellation, and never block pushes. See [operations.md](operations.md). `RepoStorage::auto_pack` (E24.9) packs the loose objects a small push left (more than 100) and combines more than 20 packs into one; the job `repositories.auto_pack` is queued by every push (`cove_core::maintenance::queue_auto_pack`).

## Custom server-side hooks: push rules (E06.13)

The server never starts programs, so Gitea's hook scripts (`pre-receive`, `update`, `post-receive` files) do
not exist here and no setting turns them on. Administrators define **push rules** instead (table
`push_rules`, `cove_core::push_rules`, MCP `create_push_rule` / `list_push_rules` / `delete_push_rule`).
A rule is data: a glob over the full reference name, the covered actions (`create`, `update`,
`force_update`, `delete`), an optional push option that lets a change pass (`git push -o <option>`), and a
message. The `pre_receive` callback evaluates the active rules of the repository and the global ones after
the built-in checks (write access, limits, protection); the first match refuses the push with
`remote: <ref>: <action> refused by push rule <id> ...` and nothing is stored. Rules apply to everyone.
Limit: a rule sees reference names, actions and push options only, not commit messages, paths or file
contents; anything beyond that is a CI job or a webhook. No REST or web page (Gitea has no such API).

## External OpenSSH mode (E06.12)

For hosts whose port 22 belongs to the system's `sshd`, git over SSH runs through two client programs that
`sshd` starts. They are not children of the server; they talk to the **running** server over the control
socket (`<data>/control.sock`), so they must run as the operating system user of the server.

```
# /etc/ssh/sshd_config
AuthorizedKeysCommand /usr/local/bin/ferabido-cove --data-dir /var/lib/cove authorized-keys %u %t %k
AuthorizedKeysCommandUser cove        # the user the server runs as; clients log in as git@host or cove@host
AcceptEnv GIT_PROTOCOL                # optional, for protocol v2
```

* `ferabido-cove authorized-keys <user> <type> <key>` asks the server (`ssh_key`) whether the key is a user's or
  a deploy key's; for a known key it prints
  `command="<exe> --data-dir <dir> serv --fingerprint SHA256:...",restrict <type> <key>`, otherwise nothing.
  The program path and data directory must not contain spaces or quotes.
* `ferabido-cove serv --fingerprint <fp>` is that forced command: it takes `SSH_ORIGINAL_COMMAND`
  (`git-receive-pack 'owner/repo'`), sends it to the server (`ssh_exec`) and relays the pack protocol. The
  server runs the same code as for its built-in SSH server (`cove_transport::ssh::serve_exec`): access,
  limits, protection and push rules all apply. Frames server to client: kind (1 stdout, 2 stderr, 3 exit
  status), length (u32 big endian), data; the client's standard input goes to the server as raw bytes.
* The tests (`crates/ferabido-cove/tests/external_ssh.rs`) replace `sshd` by a script that sets
  `SSH_ORIGINAL_COMMAND`; clone, push, an unknown key and a refused command are covered. A container test
  with a real OpenSSH in front needs a container runtime and is run by hand: start the server, set the two
  `sshd_config` lines above in an Alpine/Debian container with the same user id, `git clone
  ssh://cove@host/owner/repo.git`.
