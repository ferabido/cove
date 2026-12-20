# Benchmark against Gitea

Harness: `scripts/bench/run.py`. **Run by hand on the workstation, never in CI** (ADR 0006). First numbers: [../perf/README.md](../perf/README.md).

## What is compared

Both servers run on the same machine with their defaults (ferabido-cove: a temporary data directory; Gitea: the
container image, SQLite, no indexer), the same reference repository is pushed to both
(`scripts/reference-repos.sh medium`, or `large` for the stress case), and the same operations are timed:

| Operation | ferabido-cove | Gitea |
|---|---|---|
| clone, fetch with nothing new, ls-remote, push of one commit | git client over HTTP | git client over HTTP |
| directory listing, file read, commit log (50), one commit's diff | MCP tools `list_directory`, `read_file`, `list_commits`, `get_diff` | REST `contents`, `commits`, `git/commits/<sha>.diff` |
| blame, code search | MCP `blame_file`, `search_code` | no equivalent without the indexer: reported as not comparable |
| memory | peak RSS (`VmHWM`) of the process | `docker stats` after the run |
| idle memory, start-up | `RSS` 3 s after start and time to `/readyz`, by hand (below) | `docker stats` |

The MCP tools return results sized for a model, the REST calls return what Gitea returns; the times compare
what a client needs to get an answer, not identical payloads. Each operation runs `--runs` times (default 7),
the first run is dropped (warm-up), median and range are recorded.

## Run

```sh
cargo build --release -p ferabido-cove
scripts/reference-repos.sh medium
scripts/bench/run.py --repo target/reference-repos/medium.git --out docs/perf/first-run
# only ferabido-cove (no docker):  --only cove
```

Needs `git`, `python3` and docker (for Gitea). `results.json` and `results.md` land in `--out`; commit the
`results.md` with the machine description (CPU, RAM, disk, kernel) to `docs/perf/README.md`.

## Idle memory and start-up time

Not part of `run.py`; measured by hand on the release build, with a fresh and an existing data directory (the
first start creates the schema and takes longer):

```sh
export COVE_DATA_DIR=$(mktemp -d)/data COVE_HTTP_LISTEN=127.0.0.1:18080 COVE_SSH_LISTEN=127.0.0.1:0 \
       COVE_BASE_URL=http://127.0.0.1:18080
t0=$(date +%s%N); target/release/ferabido-cove serve >/dev/null 2>&1 & pid=$!
until curl -sf -o /dev/null $COVE_BASE_URL/readyz; do sleep 0.005; done
echo "ready after $(( ($(date +%s%N) - t0) / 1000000 )) ms"; sleep 3
grep -E 'VmRSS|RssAnon|RssFile' /proc/$pid/status; kill $pid
```

Run it twice with the same `COVE_DATA_DIR` (the second run is the existing data directory). Targets: under 100 ms
and under 50 MB ([02-architecture.md](../concept/02-architecture.md)). Current numbers and where the memory goes:
[../perf/README.md](../perf/README.md). Binary size: `ls -l target/release/ferabido-cove` (no target; 115.5 MB).

## Fairness rules

- Release build of ferabido-cove; a pinned Gitea image tag (`--gitea-image`), noted with the result.
- One run at a time; nothing else heavy on the machine; same repository, same disk.
- A number where Gitea is faster is published as it is.
- The harness sends no real credentials: the users and tokens exist only for the run, in temporary directories
  and a throw-away container that is removed at the end.
