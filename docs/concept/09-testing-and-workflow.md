# 09 – Testing and workflow

Set by the owner ([ADR 0006](../adr/0006-delivery-and-test-policy.md)):

1. **Locally, only what was just written is tested.** After writing a function, run the tests of that
   function. The complete suite is never run on the workstation.
2. **CI runs everything.**
3. **Only a finished milestone is pushed, and only then is everything tested.** One milestone at a time.

## The milestone loop

```
 start milestone Mxx
   git switch -c milestone/Mxx-<name>        (local, not pushed)
   for each issue in dependency order:
       write service, then tool, then page, then endpoint - with their tests
       run the targeted tests of what was written
       commit locally:  "E05.2: repository service"  +  "Refs #<issue>"
   all issues done -> check the milestone's acceptance sentence locally with targeted tests
 push once, open ONE pull request "Mxx <title>" (body: "Closes #..." for every issue)
   CI runs the complete suite
   red   -> read the whole run, collect ALL failures, fix them locally with targeted tests, push once
   green -> rebase-merge, tag, close the GitHub milestone, update the project page
 next milestone
```

- Nothing is pushed before the milestone is complete: no work-in-progress branches, no draft pull requests.
- CI is triggered only by a pull request to `main` and by manual dispatch, never by a plain branch push, so
  a push can never start a second, partial run.
- A red run is fixed completely before the next push. No push "to see if it helps".
- Parallel agents work inside the current milestone in local worktrees and commit locally; the lead
  integrates their commits into the milestone branch. Agents do not push and do not start CI.
- The two milestones in the ferabido repository (M01, M05) follow ferabido's own rules there. Here they are
  accepted when ferabido's main contains the work and this repository pins that revision.

## What "targeted" means

| Just written | Run locally |
|---|---|
| A service function | `cargo test -p cove-core <module>::<function>` |
| An MCP tool | the test of that tool in `cove-mcp` |
| A page or endpoint | its integration test |
| A migration | the migration test |
| Always before a commit | `cargo fmt`, `cargo clippy` for the touched crates |

Not locally: the complete workspace suite, client matrices, end-to-end browser tests, container tests.
They exist for CI. Benchmarks are the opposite: they run on the workstation and on titan, never in CI.

## Test layers

| Layer | Content | Runs |
|---|---|---|
| Unit | Pure logic inside a crate | targeted locally, all in CI |
| Service | Commands and queries against a temporary database and temporary repositories, including permission tables | targeted locally, all in CI |
| Interface | Through the harness: MCP client, HTTP client, HTML assertions; the server runs inside the test process | targeted locally, all in CI |
| Differential | Objects created by the server compared with what git creates (ids of trees, commits, merges, archives) | CI |
| Client matrices | git and ferabido clients over HTTP and SSH; git-lfs; package clients | CI |
| Contracts | MCP schema snapshots and inspector checks; Gitea's OpenAPI document; recorded webhook payloads | CI |
| Budgets | Time, query count, result size of services, tools and pages | CI on the medium reference repository, locally on the large one when asked |
| Scenarios | Whole workflows through MCP alone (M17) | CI |
| End to end | Playwright against the built binary, from M19 | CI only |
| Containers | Woodpecker, act_runner, identity providers, mail catcher, MinIO | CI only |
| Benchmarks | Against Gitea on the same host | manually, never CI |

## Isolation

Tests never touch the machine: a temporary data directory, random ports, and for every git or ferabido client
process an isolated `HOME` and `XDG_CONFIG_HOME`, `GIT_CONFIG_NOSYSTEM=1` and `GIT_CONFIG_GLOBAL` pointing
into the temporary directory. No test writes the user's git configuration. The harness provides this; tests
do not start clients any other way.

## Definition of done

An issue is done when its "done when" sentence holds, its tests exist and pass when run in a targeted way,
user-visible texts exist in English and German (web), the tool reference and configuration reference are
regenerated if touched, and it is committed with a reference to the issue.

A milestone is done when all its issues are done, its acceptance sentence was checked, the pull request is
green and merged, and the milestone is closed.

## CI workflow

One workflow, created in M00 and extended by the milestones: format, clippy, the complete test suite,
cargo-deny, the check that the server starts no programs, documentation drift checks, MCP conformance; later
the client matrices, end-to-end tests, container tests and the PostgreSQL run. Release builds are a separate,
manually started workflow (M09).
