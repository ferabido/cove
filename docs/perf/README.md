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
| git clone | **41,790** | 266 | **rgit-cove 157 times slower** |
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

1. **Clone is far slower than Gitea.** 41.8 s against 0.27 s for 7.4 MiB, with a variation of 0.03 percent
   between runs: a fixed rate, not noise. Findings so far (the cause is **not found**):
   - The server is idle (0 percent CPU) while the client waits. The server's socket holds the unsent response
     and `ss -ti` shows the connection limited by the receiver's window (`rwnd_limited` 98.9 percent, window
     about 24 KB). The git client's `strace` shows it reading 24 KB, then polling for about 250 ms before the
     next 24 KB arrives; about 120 KB/s.
   - The same request replayed with `curl`, with Python and with a slow-reading client is answered in 0.34 s
     for the whole 5 MB, with the same headers, so the response itself is correct and fast.
   - Protocol versions 0 and 2 behave the same; push, fetch with nothing new and `ls-remote` are fast.
   - TCP_NODELAY is set on accepted connections.

   The real git client therefore meets something in the byte stream or the timing of rgit-cove's response
   that `curl` does not. It needs a closer look at the response framing of the serving lane (chunk and
   sideband packet sizes, flushes) and may be a library matter (rgit): it is filed as an open point, not worked
   around here.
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
