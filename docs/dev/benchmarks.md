# Benchmark against Gitea

Harness: `scripts/bench/run.py`. **Run by hand on the workstation, never in CI** (ADR 0006). First numbers: [../perf/README.md](../perf/README.md).

## What is compared

Both servers run on the same machine with their defaults (rgit-cove: a temporary data directory; Gitea: the
container image, SQLite, no indexer), the same reference repository is pushed to both
(`scripts/reference-repos.sh medium`, or `large` for the stress case), and the same operations are timed:

| Operation | rgit-cove | Gitea |
|---|---|---|
| clone, fetch with nothing new, ls-remote, push of one commit | git client over HTTP | git client over HTTP |
| directory listing, file read, commit log (50), one commit's diff | MCP tools `list_directory`, `read_file`, `list_commits`, `get_diff` | REST `contents`, `commits`, `git/commits/<sha>.diff` |
| blame, code search | MCP `blame_file`, `search_code` | no equivalent without the indexer: reported as not comparable |
| memory | peak RSS (`VmHWM`) of the process | `docker stats` after the run |

The MCP tools return results sized for a model, the REST calls return what Gitea returns; the times compare
what a client needs to get an answer, not identical payloads. Each operation runs `--runs` times (default 7),
the first run is dropped (warm-up), median and range are recorded.

## Run

```sh
cargo build --release -p rgit-cove
scripts/reference-repos.sh medium
scripts/bench/run.py --repo target/reference-repos/medium.git --out docs/perf/first-run
# only rgit-cove (no docker):  --only cove
```

Needs `git`, `python3` and docker (for Gitea). `results.json` and `results.md` land in `--out`; commit the
`results.md` with the machine description (CPU, RAM, disk, kernel) to `docs/perf/README.md`.

## Fairness rules

- Release build of rgit-cove; a pinned Gitea image tag (`--gitea-image`), noted with the result.
- One run at a time; nothing else heavy on the machine; same repository, same disk.
- A number where Gitea is faster is published as it is.
- The harness sends no real credentials: the users and tokens exist only for the run, in temporary directories
  and a throw-away container that is removed at the end.
