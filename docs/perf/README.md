# Performance results

First run of the benchmark against Gitea ([docs/dev/benchmarks.md](../dev/benchmarks.md)), made for E24.9 on
2026-12-17. **The performance gate is not met**: see "What is not met". The numbers are as measured; nothing
was tuned for them.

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

E24.9 therefore stays open. Everything else is faster than Gitea, usually by a wide margin.

## Repeating it

```sh
cargo build --release -p rgit-cove
scripts/reference-repos.sh medium
scripts/bench/run.py --repo target/reference-repos/medium.git --gitea-image gitea/gitea:1.24.6 --out bench-out
```
