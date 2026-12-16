# Service budgets and reference repositories (E24.3)

Budget tests assert **time**, **query count** and **result size** of a service or tool on a realistic
repository. They are the guard against a code service that quietly becomes quadratic. Everything lives in
`cove-test`: the generator (`reference.rs`), the harness (`budget.rs`), the limits (`budgets.toml`) and the
tests (`tests/budgets.rs`).

## Reference repositories

`scripts/reference-repos.sh [small|medium|large|all]... [--dir <dir>]` (default: small and medium) prepares
bare repositories in `$COVE_TEST_REFERENCE_DIR`, else `target/reference-repos`. It runs the Rust binary
`cargo run -p cove-test --bin reference-repos`, which writes a `git fast-import` stream through the isolated
`GitClient` (the git CLI is a client here; the server never starts it).

| Size | Commits | Files (tip of `main`) | Pack | Build |
|---|---|---|---|---|
| small | 30 | 61 | 0.2 MB | < 1 s |
| medium | 3,000 | 1,501 | 8 MB | < 1 s |
| large | 100,000 | 50,001 | 195 MB | ~ 20 s |

All of them contain renames (every 8th `main` commit after the files exist), binary files (NUL bytes), big
files (64 KiB / 2 MiB / 8 MiB, not changed after creation), a file in a directory 40 levels deep, names with
spaces and non-ASCII characters, branches `feature/alpha/one`, `feature/beta`, `release/1.0`, `main`, tags
(lightweight, with slashes, annotated) and one merge. `README.md` changes in about a quarter of the commits
(a long history of one file).

Deterministic: fixed authors, dates (`FIXED_TIME` + 10 minutes per commit) and contents, so object ids are
stable. **Caching**: every repository carries `cove-reference.json` (a `Manifest`) with a version stamp
(`GENERATOR_VERSION` plus the parameters). `reference::ensure` returns the cached repository when the stamp
matches and rebuilds otherwise; a repeated run does nothing. Change `GENERATOR_VERSION` whenever generated
history changes. Parallel test processes build into a private directory and rename it into place.

The manifest names what tests look for: `tip`, `root`, `middle`, `branches`, `tags`, `hot_file` (with the
number of commits that changed it), `deep_file`, `unicode_file`, `binary_file`, `big_files`, `rename`
(old path, new path, `main` commit index). Use it instead of hard-coding paths. `files` counts the tip tree
of `main`; the alpha branch's files are not merged into it (the merge commit keeps the tree of `main`).

## Profiles and limits

`COVE_TEST_BUDGET_PROFILE` selects the profile: `ci` (default; medium repository, generous limits, runs in CI) or
`local` (large repository, the real limits). `crates/cove-test/budgets.toml` is the only place for limits:

```toml
[ci.limits."code.tree"]
ms = 2000        # wall-clock
queries = 12     # store queries of all server tasks meanwhile
bytes = 200000   # result size, as the test reports it
```

Every name must exist in both profiles (a unit test checks it); a limit left out is not checked. The `local`
limits of the existing budgets are first estimates; calibrate them on the workstation with a release build
(`cargo test --release -p cove-test --test budgets` with `COVE_TEST_BUDGET_PROFILE=local`) and tighten them.
`COVE_TEST_BUDGET_REPORT=<file>` appends every measurement as a JSON line (name, ms, queries, bytes and the
limits) for that purpose; every check also prints the line.

## Writing a budget test

```rust
use cove_test::budget::{BudgetHarness, json_size};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_tree() {
    let Some(h) = BudgetHarness::start().await else { return }; // None: no git client (CI requires one)
    let manifest = &h.reference.manifest;          // paths, ids, counts of the reference repository
    let ctx = h.server.services();                 // &cove_core::Ctx
    let listing = h
        .check("code.tree", async {                // name from budgets.toml, both profiles
            let page = cove_core::code::list_tree(ctx, &h.actor(), /* repo ref: h.repo.id, "alice/reference" */).await.unwrap();
            let bytes = json_size(&page);          // size of the result: json_size, a length, or 0
            (page, bytes)
        })
        .await;                                    // asserts time, queries, bytes; returns the value
    assert!(!listing.items.is_empty());            // correctness assertions stay in the test as usual
    h.server.shutdown().await;
}
```

`BudgetHarness` holds `server`, `git`, `budgets`, `reference`, `repo` (imported as the public repository
`alice/reference`), `owner`, plus `repo_dir()`, `clone_url()` and `actor()`. `start_with(Profile::Local)`
forces a profile. For an MCP tool use `h.server.mcp(None).await` and measure the call (the size is the
length of the result text). For HTTP use the same pattern around `h.server.client().get(...)`; the
query count is taken from the store, so work on the server's own tasks is counted too.

Steps to add a budget: (1) add `"<name>"` with limits to **both** profiles in `budgets.toml`; (2) add a
test to `tests/budgets.rs` (one per service or tool, named like the budget); (3) run it with
`cargo test -p cove-test --test budgets <name>`.

## Placeholders for the code services

One budget test each, added by the issue that builds the service (the tests must call the real service, so no
ignored stubs exist):

| Budget name | Service / tool | Issue |
|---|---|---|
| `code.tree` | directory listing with last commits (cold, then through the cache) | E07 (done: `budgets.rs::code_tree`) |
| `code.file` | file reading (text, binary, big file) | E07 |
| `code.history` | history of a branch and of a path (follows renames) | E07 |
| `code.diff` | diff of a commit and between refs | E07 |
| `code.search` | code search (done, E07.5) | E07 |
| `code.history` | first page and page 1,000 of the log, history of the hot file (follows renames) | E07 (done: `code_history`) |
| `code.diff` | diff of a commit and between refs | E07 (done: `code_diff`) |
| `code.search` | code search | E07 |
| `mcp.code_exploration` | a scripted exploration of the reference repository through the `code` toolset (done, E07.7) | E07 |
| `mcp.*` | other MCP tools on top of them | E24.x per tool |
| `pages.home`, `pages.tree`, `pages.tree_deep`, `pages.refs`, `pages.not_modified`, `pages.commit` (E07.22), `pages.compare` (E07.27) | code pages over HTTP, 304 on an unchanged tip | E24.8 (done: `tests/budgets_pages.rs`) |

## What is budgeted today

`repos.get`, `repos.list` (repository services); `git.ls_remote`, `git.clone`, `git.fetch_noop`,
`git.clone_shallow` (smart HTTP of the imported reference repository); `code.tree`, `code.history`,
`code.diff` (E07.3, E07.4, E07.6) and `mcp.code_exploration` (E07.7). The code budget tests also compare the services with the git client on
the reference repository: the log (every page against `git rev-list`, also page 1,000 on the large
repository), the history of the hot file, the diff of commits and comparisons in both forms against
`git diff --numstat -M`, and the last commit per entry against `git log -1`.

### Code pages (E24.8)

`crates/cove-test/tests/budgets_pages.rs` requests the pages of the public reference repository as an
anonymous visitor: `pages.home` (cold, then warm), `pages.tree` (the first directory of the root),
`pages.tree_deep` (the directory of the 40-levels-deep file: a long path costs eight reference lookups before
the reference is found), `pages.refs` (branches, tags) and `pages.not_modified` (the conditional request for an
unchanged tip: 304, no body, no git work). The size is the response body. The ETag choice (what is in the key,
why the CSRF token is) is documented in `code_pages/mod.rs` and `docs/dev/web.md`.

### MCP code exploration (E07.7)

`crates/cove-test/tests/mcp_code_exploration.rs` plays an agent that knows the repository only through the
`code` toolset (anonymous connection to the public reference repository): list branches and tags, list the
root and a subdirectory, find the deep file, read lines 1-40 of the hot file, search for a line of it, page
twice through the hot file's log, get a commit and its diff (statistics, then one patch), compare
`feature/alpha/one` with `main`, and blame 50 lines. Every call is 24 KiB or less (the tool output budget);
the budget `mcp.code_exploration` caps the whole script at **48,000 bytes of result text in all**
(measured on the medium repository: about 21,000), 80 store queries and 20 s (`ci`). The `local` limits
(large repository) are estimates: 60 queries, 8 s.

## CI

The `test` job caches `~/reference-repos` (key: hash of `reference.rs`), runs `scripts/reference-repos.sh
medium`, and the ordinary test step then runs `tests/budgets.rs` with `COVE_TEST_BUDGET_PROFILE=ci`. The large
repository is never built in CI. Benchmarks against Gitea (E24.4) reuse the same repositories.
