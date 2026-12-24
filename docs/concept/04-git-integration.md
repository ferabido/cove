# 04 – git through the ferabido library

Rule ([ADR 0002](../adr/0002-git-through-the-ferabido-library.md)): every git operation is a call into the ferabido
library inside the server process. The server starts no `git`, no `ferabido` and no helper program. `cove-git` is
the only crate with a dependency on ferabido.

## What ferabido offers today

State of `ferabido/ferabido` main on 2026-12-13.

| Part | Content |
|---|---|
| Facade `ferabido` (package `ferabido-lib`) | `Repository` (`Send + Sync`), opened isolated from environment and machine configuration; objects (`find_*`, `blob_reader`, `write_blob`); references (`for_each_ref`, `transaction`); `log`, `diff`, `blame`, `grep`, `merge_base`, `is_ancestor`; `merge_trees` in memory with conflict list; `fetch`, `push`, `clone`; maintenance (`gc`, `repack`, commit-graph); `verify_commit`, `verify_tag`; `Cancel` tokens. No printing, no exit, no use of the current directory |
| Crate `ferabido-server` | Wire protocol: `upload_pack`, `receive_pack` with a `Backend` trait, HTTP backend, daemon |

## What is missing

ferabido's server side still follows git's process model. These gaps are the epic E02; the work happens in the
ferabido repository and two milestones of this plan wait for it.

| Issue | Gap today | Needed for | Milestone |
|---|---|---|---|
| E02.1 | The `pack-objects` driver lives in the command line crate | serving fetches | M01 |
| E02.2 | upload-pack starts `pack-objects` as a child | serving fetches | M01 |
| E02.3 | Pack ingestion (`index-pack`, `unpack-objects`) and the connectivity check live in the command line crate | serving pushes | M01 |
| E02.4 | The only `receive_pack::Backend` is in the command line and starts children; hooks are scripts | serving pushes, in-process rules | M01 |
| E02.5 | No facade call to serve on an open handle | HTTP and SSH transport | M01 |
| E02.6 | Serving path not covered by the purity check and the concurrency tests | one shared handle for all requests | M01 |
| E02.7 | No tree editor and no `commit_tree` in the facade | commits through MCP, merges, web editor | M05 |
| E02.8 | No "last commit per path" | directory listings | M05 |
| E02.9 | Archive engine lives in the command line crate | archive downloads | M05 |
| E02.10 | No direct commit count and ahead/behind calls | branch lists, counters | M05 |
| E02.11 | No access to the signed payload of commits and tags | signature verification without gpg | M05 |
| E02.12 | No in-memory cherry-pick and rebase | rebase and squash merges, revert | M05 |
| E02.13 | No patch application to a tree | `apply_patch` tool, suggestions | M05 |
| E02.14 | SSH transport starts `ssh`; proxy and TLS settings come from the environment | mirrors over SSH | M36 |

There is no fallback through child processes. If a library issue is late, the milestone that needs it waits
and work continues in a milestone that does not.

## How the forge uses the library

| Forge operation | Library call |
|---|---|
| Create a repository | `Repository::init` (bare, SHA-1 or SHA-256) |
| Fetch, clone | `serve::upload_pack` on the cached handle, streamed |
| Push | `serve::receive_pack` with the forge's hook callbacks |
| Directory listing with last commits | tree lookup, last-commit call, cache by commit and directory |
| File, raw, blame, log, diff, compare, search | `blob_reader`, `blame`, `log`, `diff`, `merge_base`, `grep` |
| Commit from MCP, web editor, wiki | tree editor, `commit_tree`, reference transaction |
| Mergeability | `merge_trees`, cached by the pair of tips |
| Merge commit, squash, rebase, fast-forward | `merge_trees`, in-memory picks, `commit_tree`, one reference transaction |
| Archive | archive call, streamed and cached |
| Mirrors, imports | `fetch`, `push` with a host connector |
| Maintenance | `gc`, `repack`, commit-graph, bitmaps, on a schedule |
| Signatures | signed payload from the library, verification in the server |

## Hooks are callbacks

Gitea installs hook scripts that call back into the server over HTTP. Here the receive-pack backend takes a
Rust trait object:

- **pre-receive**: write access, protected branches and tags, size limits, required signatures, LFS locks.
  It can send text to the pushing client.
- **post-receive**: statistics, default branch on the first push, the "pushed" event (from which closing
  keywords, mergeability, webhooks, notifications and the event feed follow), a hint with the pull request
  link.
- **proc-receive**: the AGit flow (M42), built: see `docs/dev/git.md`.

Custom hook scripts are an opt-in feature for administrators (M48) and the one documented exception to
"no child processes".

## No work trees

Merges, conflict checks, commits from tools and the web editor, reverts and suggestions work on trees in
memory. No temporary clone is created, nothing is checked out, no index file is written.

## Working on the library

- The work is done in the ferabido repository with ferabido's rules: clean room (git's sources are not read;
  behaviour comes from documentation and from experiments with the git program), its conformance gate, its
  own branches and CI.
- ferabido-cove pins ferabido by exact version from crates.io. For work on both repositories at once a local `[patch]` override is
  documented in `docs/dev/` (M00) and never committed.
- The tracking issues live here (area `ferabido-lib`). Matching issues may be filed in the public ferabido
  repository when worded neutrally: they describe the library function and do not mention this private
  project (owner, 2026-12-13).
- A library issue is closed here when ferabido-cove pins a version that contains the change.

## Tests

- Differential tests against the real git program for everything that creates objects (trees, commits,
  merges, picks, patches, archives): identical ids. git is a test dependency only.
- Client compatibility matrices with git and ferabido clients over HTTP and SSH.
- The harness records every process the server starts; the list must be empty.
