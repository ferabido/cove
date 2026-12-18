# Performance results

Benchmark against Gitea ([docs/dev/benchmarks.md](../dev/benchmarks.md)), made for E24.9 on 2026-12-17, and
the local re-measure after the fixes of the same day (below, "Second run"). The numbers are as measured.
**The comparison with Gitea on titan is still to be made**: every titan row says "to re-measure".

## Second run: local re-measure after the fixes (2026-12-17)

Same workstation, release build of branch `followup/perf` (`cargo build --release -p rgit-cove`, default
settings), 8 to 20 other processes compiling at the time (load average 8 to 20 of 32), so times carry noise.
Idle memory is `VmRSS` three seconds after start, read from `/proc/<pid>/status`; start to ready is the time
from `exec` to the first `200` of `/readyz`.

| | First run | Now | Target ([02-architecture.md](../concept/02-architecture.md)) |
|---|---:|---:|---|
| Idle memory, existing data directory | 89 MiB (anon 36, mapped binary 51) | **48 to 49 MiB** (anon 8.8, mapped binary 37) | under 50 MB: met (see the note on MB) |
| Idle memory, fresh data directory | 92 MiB | 51 MiB (anon 10.9, mapped binary 37.5) | under 50 MB: 1 MiB over |
| Start to ready, existing data directory | 58 ms | **23 to 31 ms** | under 100 ms: met |
| Start to ready, fresh data directory (first start ever) | 126 to 177 ms | 110 to 116 ms; 140 to 164 ms in the E24.9 re-measure under load 8 to 21 (base binary 164 to 178 ms there) | under 100 ms: **not met**, one time only (see "Start of a fresh data directory") |
| Binary size | 130.5 MB (124.5 MiB) | 115.5 MB (110.2 MiB) | none set |
| Peak memory after the whole benchmark run | 235 MiB | 203 MiB | none set |
| Gitea (titan) | to re-measure | to re-measure | |

Note on MB: the target says "50 MB". 49 MiB is 51 MB, so against 50 * 10^6 bytes the idle size is 1 MB over and
against 50 MiB it is under. Memory that the process maps from its own binary (37 MiB, shared with the page
cache) is counted, as `docker stats` and `ps` count it.

| Operation | rgit-cove (release, 7 runs, median) | First run | Gitea (titan) |
|---|---:|---:|---|
| git clone | 463 ms | 41,790 ms before the `TCP_MAXSEG` fix | to re-measure |
| git fetch, nothing new | 17.0 ms | 14.4 ms | to re-measure |
| git ls-remote | 11.6 ms | 9.1 ms | to re-measure |
| git push of one commit | 40.2 ms | 77.7 ms | to re-measure |
| directory listing (MCP) | 1.2 ms | 0.8 ms | to re-measure |
| file read (MCP) | 1.1 ms | 0.9 ms | to re-measure |
| commit log, 50 entries (MCP) | 1.4 ms | 1.2 ms | to re-measure |
| diff of one commit (MCP) | 0.8 to 2.0 ms, median 1.2 | 0.8 ms | to re-measure |
| blame (MCP) | 26.2 ms | 24.8 ms | not comparable |
| code search (MCP) | 15.1 ms | 15.1 ms | not comparable |

The clone is 90 times faster than before the `TCP_MAXSEG` fix and now takes 0.46 s for the medium repository in a
release build (Gitea's 0.27 s in the first run came from the same machine, through docker-proxy; both are to be
compared again on titan). Differences of a few tenths of a millisecond in the small rows are the loaded
machine, not changes of the code.

### Why the clone is 590 ms against Gitea's 300 ms (E24.9, 2026-12-18)

The benchmark (median of 7, same machine) says `git clone` over HTTP: rgit-cove 590 ms, Gitea 300 ms. Measured on
the medium reference repository (21,019 objects, 7.2 MB pack), release build, a manually started server:

| Measurement | Time |
|---|---:|
| `git clone` HTTP (`GIT_TRACE2_PERF`): whole 455 ms, of which `git fetch-pack` + `index-pack` 376 ms, checkout 45 ms | 455 ms |
| `git clone` SSH, same server | about 515 ms (HTTP in the same run: about 510 ms) |
| One `POST git-upload-pack` (protocol v2, `want HEAD`, `done`) with curl: first byte after 1.5 ms, complete after | 375 to 415 ms |
| Server CPU time for that one request (`/proc/<pid>/stat`) | 830 ms CPU in 380 ms wall (the delta search runs on all cores) |
| The library call alone, `rgit::serve::upload_pack` into a byte counter, no HTTP, no executor (`cargo run --release -p cove-git --example upload_pack_bench -- <repo> <commit>`) | 440 to 480 ms |
| `git pack-objects --revs --stdout --thin` (git 2.5x, same repository) | **75 ms**, 7.19 MB |
| the same with `--no-reuse-delta --no-reuse-object` | 420 to 430 ms, 4.88 MB |

What follows from it:

* **The transport is not the cause.** The HTTP request (about 400 ms wall) takes no longer than the library call
  alone (about 450 ms), the first byte comes after 1.5 ms (the stream starts at once), SSH and HTTP clone take the
  same time, so neither the 16 KiB `TCP_MAXSEG`, nor chunking, sideband framing, flushes nor the executor hand-off
  costs anything measurable: the sender is never the one waiting for the socket, the whole time is the pack being
  made.
* **The pack is made from scratch every time.** The progress lines of the answer say `Compressing objects: 100%
  (19745/19745)` and `Total 21019 (delta 10014), reused 0 (delta 0), pack-reused 0 (from 0)`. `perf` (cpu-clock,
  no call graph) over the library call: `rgit_pack::write::encode::create_delta` 16 %,
  `DeltaIndex::new` 2 %, zlib-rs deflate (`longest_match`, `deflate_medium`, `flush_block_only`, heap) about 20 %,
  inflate of the stored objects (`inflate_fast`, `inflate_table`) about 6 %, SHA-1 4 %. That is the delta search and
  recompression that git skips by copying the stored, already compressed deltas.
* **With the same work git is as slow:** `git pack-objects` without reuse needs 420 ms and makes a 4.9 MB pack,
  rgit needs 450 ms and makes 4.98 MB. The library's pack writer is on par with git; what is missing is the reuse.
  Gitea (git) reuses, answers in 75 ms and sends the 7.2 MB as stored; the client then needs 10 to 20 ms more
  index-pack time for the larger, delta-rich pack, but that is far less than 375 ms.

**Cause: a gap in the rgit library (pinned rev b8274d99), not in rgit-cove.** `rgit_pack::write` has pack reuse
(`WriteOptions::reuse_delta` / `reuse_object`, both on by default), but `pack_gen::generate` takes the packs from
`repo.odb.packs()` (`crates/rgit-server/src/pack_gen/mod.rs`, also the bitmap code), and that is `Some` only for a
database made by `ObjectDatabase::open_with_packs(_reusing)` (the git command line does that, `rgit-cli`
`odb_env::open_with_packs`). `rgit::Repository` (`rgit-porcelain` `repo.rs`) builds its database with
`ObjectDatabase::open` and `push_store(<PackStore>)`, which leaves the `packs` field `None`. So for every
repository opened through the library facade `packs` is empty, nothing is reused, and every fetch is a full
delta search plus deflate. `rgit::serve::upload_pack` hands exactly that `Repository` over (`odb: &repo.odb`), and
`OpenOptions` has no knob that changes it, so rgit-cove cannot fix it without own plumbing. Wanted in the library:
`Repo::open` records the main `PackStore` as `odb.packs` (and the alternates' as `alternate_packs`), or
`pack_gen` takes the packs from the `Repository`'s pack sets (`Repo::pack_sets`). Expected result: the clone of
the medium repository drops from about 450 ms of server time to about 75 ms, and the CPU use of every fetch of a
larger repository falls by the same factor. To verify after bumping the rev: the answer must say `reused N`
with `N` near the object count, and the example above must print about 75 ms.

Nothing was changed in rgit-cove for this; the numbers of the table above stand. The Gitea run was not repeated
(no change).

### Where the idle memory and the start-up time went

Measured, not guessed: a sampler that reads `RssAnon` and `RssFile` every 2 ms next to the debug log, `perf`
(software events, no call graphs are allowed on this machine) and `strace -ttt`.

| Finding | Evidence | Fix |
|---|---|---|
| The JSON Schemas of all 347 MCP tools were generated while the server was built. 25 MiB of anonymous memory in about 26 ms: `RssAnon` rose from 6 to 32 MiB between the bootstrap log line and the SSH server start, and `perf` showed `cove_mcp::registry::portable` and the schemars serializer in the profile. | idle 89 MiB -> 50 MiB, start 58 ms -> 33 ms | each tool builds its definition on first use (`cove-mcp` `registry.rs`): the first `tools/list` pays for the tools it lists, a call pays for its own tool |
| Two outgoing HTTP clients (authentication sources, client metadata documents) were built at start. Building a reqwest client with rustls loads the system trust roots: the bundle and a walk over the many small files in `/etc/ssl/certs`, twice (`strace` shows an `openat` per file; about 20 ms of the 300 ms strace timeline). | idle -1.3 MiB, start about -3 ms | both clients are built at the first request |
| The symbol table was in the binary. | 130.5 MB -> 115.5 MB | `strip = "symbols"` |

What was checked and does not matter: the number of Tokio worker threads (33 on this machine; `TOKIO_WORKER_THREADS=4`
changes idle RSS by 0.6 MiB, thread stacks are not touched), glibc arenas (`MALLOC_ARENA_MAX=2` -0.5 MiB), the
SQLite pools (one writer, readers opened on demand), the SSH host key (ed25519, 0.1 ms) and the data directory
set-up.

What is left of the idle memory: 37 MiB are pages of the binary itself that the kernel maps in 64 KiB steps
around every touched page (`fault-around`); building the routes touches code all over the 82 MB text section
(switching the web UI off removes 11 MiB). This cannot be lowered by the code without making the routers lazy;
the anonymous part is 8.8 MiB.

### Start of a fresh data directory (E24.9, 2026-12-18)

Measured with the release build, 10 starts each (the first of 11 dropped), a new data directory for every
start, `exec` to the first `200` of `/readyz`, base and new binary alternating, on a loaded machine (load
average 8 to 21 of 32, so every number is higher than on an idle one; the existing data directory took
23 ms in both binaries).

| Where the time goes (fresh start, `Store::open` alone: 117 ms in this load) | Finding |
|---|---|
| `fsync` per migration commit | none: with `synchronous=NORMAL` in WAL mode a commit does not sync (`strace`: 13 `fsync` calls in the whole start, 5 ms each, 4 of them while switching the new file to WAL). Running the migrations with `synchronous=OFF` in the same WAL file changed nothing (171 ms against 172 ms) |
| write-ahead log | about 25 ms: every DDL statement re-reads the schema pages through the WAL index, and automatic checkpoints copy pages back. With no WAL (journal in memory) the same migrations took 93 instead of 117 ms |
| the SQL itself | about 75 ms (`migrator.run` alone with no log: 73 to 76 ms; the whole SQL through `sqlx::raw_sql` on `:memory:` 70 to 90 ms; `sqlite3 :memory:` 56 to 70 ms). `foreign_keys=OFF`, a larger page cache and `temp_store=MEMORY` did not change it measurably. sqlx's own bookkeeping (checksums, the migrations table) is small beside it |
| rest of the start | the same as with an existing directory (23 ms) |

Fix: a first start now builds the database in `<db>.new` (journal in memory, `synchronous=OFF`, no WAL), puts the
finished file into WAL mode, syncs it and renames it onto `rgit-cove.db`. Schema and migration history are
unchanged (same `_sqlx_migrations` rows, same checksums). The database path never holds a half-migrated file:
a start that dies before the rename (process, power) leaves only `rgit-cove.db.new*`, which the next start
deletes before it begins again. Durability after the start is unchanged (the file is synced before the rename,
the normal settings apply from the first open).

| Start to ready, fresh data directory | median of 10 |
|---|---:|
| before | 164 to 178 ms (two runs of 10, load 8 to 21) |
| after | 140 to 164 ms (two runs of 10) |
| `Store::open` alone, in-process | 117 ms -> 97 to 100 ms |

So the first start gains 15 to 35 ms, but **the target of 100 ms is still not met** on this machine under this
load: about 75 ms of SQLite executing the 111 migrations is left, and only a squashed baseline for new
instances would remove it (not done: it changes the migration history, and this issue forbids that).

Outgoing webhooks (same issue): the sender made a new HTTP client, and so loaded the system trust roots,
for every delivery. It now builds one client at the first request and reuses it and its connection pool; the
timeout is set per request and the checked addresses are pinned in the client's resolver, so the protection
against internal addresses is unchanged. `docs/dev/hooks.md` describes the rules.

## First run (before the fixes above)

The tables and the list below are the first run as it was; the second run above supersedes its memory and
start-up rows.

## Setup

| | |
|---|---|
| Machine | the developer workstation: AMD Ryzen 9 5950X (16 cores, 32 threads), 125 GiB RAM, Linux 7.3.6, temporary files on tmpfs. **Not** titan (the task for this run excluded it); other agents compiled on the machine during the run (load average about 8 of 32), so absolute times carry noise; the clone result below is far outside it. |
| rgit-cove | release build of the M49 branch (`cargo build --release -p rgit-cove`), default settings, new data directory |
| Gitea | `gitea/gitea:1.24.6` container, SQLite, no indexer, started and removed by the harness (no container is left) |
| git client | 2.56.1 |
| Repository | `scripts/reference-repos.sh medium`: 3,000 commits, 21,030 objects, 7.4 MiB pack |
| Method | `scripts/bench/run.py --repo target/reference-repos/medium.git --gitea-image gitea/gitea:1.24.6`, 7 runs per operation, first run dropped, median |

## Results (median of 7, milliseconds)

| Operation | rgit-cove | Gitea | |
|---|---:|---:|---|
| git clone | **41,790** (before the fix below; debug build after it: 800–900) | 266 | slower before the fix; re-measure in release |
| git fetch, nothing new | 14.4 | 17.9 | faster |
| git ls-remote | 9.1 | 12.7 | faster |
| git push of one commit | 77.7 | 286.6 | faster |
| directory listing (MCP tool / REST) | 0.8 | 22.7 | faster |
| file read | 0.9 | 24.3 | faster |
| commit log, 50 entries | 1.2 | 243.1 | faster |
| diff of one commit | 0.8 | 20.0 | faster |
| blame (MCP only) | 24.8 | not comparable | |
| code search (MCP only) | 15.1 | not comparable | |

The MCP tools return results sized for a model and the REST calls return what Gitea returns, so the
code-reading rows compare what a client needs to get an answer, not equal payloads.

Memory and start, measured separately on the same build:

| | rgit-cove | Gitea | Target ([02-architecture.md](../concept/02-architecture.md)) |
|---|---:|---:|---|
| Idle memory (resident, 3 s after start, 5 starts) | 84 to 86 MiB | 159.5 MiB after the run | under 50 MB: **not met** |
| Peak memory after the whole run | 235 MiB | 159.5 MiB (`docker stats`, after the run) | none set |
| Start to ready (`/readyz`, 5 starts) | 121 to 133 ms | n/a | under 100 ms: **not met** |
| Binary size | 123 MiB (release profile as built) | n/a | none set |

## What is not met

1. **Clone was far slower than Gitea: cause found and fixed (2026-12-17).** The run above measured 41.8 s
   against 0.27 s for 7.4 MiB. The cause is TCP on loopback, not the response itself:
   - On loopback the send segment size (MSS) is 32 to 64 KiB. The git client's receive window shrank to
     24 KiB early in the transfer (`ss -tnim` on the client socket: `rcv_wnd:24576`, `rb131072`,
     `rcv_space:26112`) and receive-buffer autotuning never grew it again, because it measured the stalls
     themselves as the round trip (`rcv_rtt` about 207 ms).
   - With a window smaller than one segment, Linux does not send a partial segment (silly-window avoidance).
     It waits for the persist timer, about 200 ms, and then sends one window: 24 KiB per 200 ms, about
     120 KB/s. The client's `strace` shows exactly that: `git-remote-http` reads everything at once and then
     waits in `pselect` until the socket has data again.
   - Over a real network the MSS is about 1448 bytes, far below any window, so this hits clients on the same
     host only: a local git, CI on the server, benchmarks. The Gitea run went through docker-proxy, whose
     writes did not trigger it.
   - Fix: the HTTP listener bounds the segment size to 16 KiB (`TCP_MAXSEG`, `crates/rgit-cove/src/http.rs`,
     with a test). The same clone (debug build, same machine) went from 42.1 s to 0.8 to 0.9 s in four of four
     runs. The release numbers in the table above still need a new run.
2. **Idle memory** 85 MiB against the target of 50 MB, and **start to ready** 125 ms against 100 ms.
3. **Peak memory** after a clone, a push and the reads is 235 MiB, 75 MiB more than Gitea's container after
   the same run.
4. The comparison on **titan** that the plan names was not made (excluded for this run); the numbers above
   are from the workstation.

E24.9 therefore stays open until the titan comparison is made (see the second run above for what the fixes changed).
Everything else was faster than Gitea, usually by a wide margin.

## Repeating it

```sh
cargo build --release -p rgit-cove
scripts/reference-repos.sh medium
scripts/bench/run.py --repo target/reference-repos/medium.git --gitea-image gitea/gitea:1.24.6 --out bench-out
```
