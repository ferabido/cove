# Continuous integration

The workflow is `.github/workflows/ci.yml`. It implements ADR 0006 ([delivery and test
policy](../adr/0006-delivery-and-test-policy.md)): CI runs the complete suite once per finished milestone.

## Triggers

- `pull_request` with base branch `main`: the milestone pull request.
- `workflow_dispatch`: manual start, for the rare case that a run must be repeated without a push.
- Never `push`. A plain branch push starts nothing; this is deliberate. Do not add a `push` trigger.

A concurrency group per pull request (`ci-<number>`, manual runs: `ci-<ref>`) with `cancel-in-progress`
makes a newer push to the pull request cancel the run in progress.

## Jobs

| Job | What it runs | Fails when |
|---|---|---|
| `fmt` | `cargo fmt --all --check` | formatting differs from `rustfmt.toml` |
| `clippy` | `cargo clippy --workspace --all-targets -- -D warnings`, then `cargo doc --workspace --no-deps` with `RUSTDOCFLAGS=-D warnings` | any warning, any broken documentation link |
| `test` | `cargo test --workspace --all-targets --no-fail-fast`, then `cargo test --workspace --doc --no-fail-fast` | any failing test or doc test; `--no-fail-fast` shows every failure of a run at once |
| `test` (budgets) | the same `test` job prepares the medium reference repository (`scripts/reference-repos.sh`, cached) and runs `crates/cove-test/tests/budgets.rs` with `COVE_TEST_BUDGET_PROFILE=ci` | a service or transport exceeds its time, query or size budget (docs/dev/budgets.md) |
| `deny` | `cargo deny check licenses advisories bans sources` with `deny.toml` | GPL/AGPL/LGPL or unlisted license, advisory, banned crate, unknown source |
| `msrv` | `cargo check --workspace` on Rust 1.94 | the code needs a newer compiler than `rust-version` |
| `no-processes` | `scripts/check-no-processes.sh` | server code starts a program (see below) |
| `mcp-conformance` | builds `ferabido-cove`, runs `scripts/mcp-conformance.sh` and `scripts/mcp-oauth-check.sh` | the MCP inspector CLI gets an error from `tools/list` or a `tools/call` of `list_users`; the headless OAuth client fails a step of the flow |
| `e2e` | builds `ferabido-cove`, runs `scripts/e2e.sh` (Playwright, Chromium) | a browser flow of the web smoke suite fails; screenshots and traces are uploaded as the `e2e-failures` artifact |

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1) and in the workflow, so a new Rust release
cannot turn a run red with a new lint or deprecation; move both together and on purpose. The `msrv` job
checks the minimum supported version with `cargo +1.94`, which wins over the file.

`RUSTFLAGS=-D warnings` is set for all jobs. The build cache is Swatinem/rust-cache, keyed by the
toolchain, the `Cargo.lock` and the job name. When the MSRV changes, change `rust-version` in `Cargo.toml`
and the toolchain in the `msrv` job together.

Later milestones extend this workflow (documentation drift, client matrices, end-to-end and
container tests). Benchmarks never run in CI.

## The no-process check

The server never starts `git`, `ferabido` or any other program (CLAUDE.md). `scripts/check-no-processes.sh`
scans `crates/*/src/**/*.rs` and `crates/*/build.rs` of every crate except `cove-test` for:
`std::process::Command` and `process::Command` (also inside `use` groups), `Command::new`,
`tokio::process`, `std::os::unix::process`, calls of `fork`, `vfork`, `exec*`, `posix_spawn*`, and the crates
`duct`, `subprocess` and `xshell`. Lines that are only a `//` comment are ignored.

Policy:

- `crates/cove-test` is not scanned: the harness may start git and ferabido clients for tests.
- `crates/*/tests/` is not scanned: integration tests may use the harness clients.
- Unit tests inside `src/` must not start programs either. A test that needs a client lives in a `tests/`
  directory or in `cove-test`.
- If the ferabido library lacks something, do not work around it with a program: open an issue of epic E02.

Run it locally with `just no-processes` or `scripts/check-no-processes.sh`.

### Exceptions

`ci/process-allowlist.txt` lists documented exceptions, one per line:

```
crates/cove-foo/src/bar.rs:Command::new("tool")  # why this is unavoidable
```

The part before `#` is a repository-relative path, a colon, and a fixed string that must occur on the
offending line. The reason after `#` is mandatory; an entry without one makes the script fail. The list is
empty and an entry needs the owner's agreement.

## MCP conformance

`scripts/mcp-conformance.sh [binary]` starts the built server on a temporary data directory and a free port
with a bootstrap administrator (`COVE_BOOTSTRAP_*`, token file), then runs the MCP inspector's command line
(`npx @modelcontextprotocol/inspector --cli`, version pinned in the script as `INSPECTOR_VERSION`) with the
bearer token: `--method tools/list` and `--method tools/call --tool-name list_users`. It checks the result
and fails on any error; the server and the directory are removed at the end. It needs node and npx and runs
locally as well: `scripts/mcp-conformance.sh` (builds `ferabido-cove` when `target/debug/ferabido-cove` is missing).
Move the inspector version on purpose, like the toolchain.

`scripts/mcp-oauth-check.sh [binary]` (E03.18) runs the same job's second step: the server starts with a
bootstrap administrator who has a password (`COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE`), and
`scripts/mcp-oauth-client.mjs` runs the OAuth flow of the MCP authorization specification with the
TypeScript SDK's own OAuth client (`@modelcontextprotocol/sdk`, version pinned in the script as
`SDK_VERSION`, installed into the temporary directory): discovery from the resource metadata, dynamic
client registration, PKCE, the `resource` indicator, the code exchange. The browser is a scripted one that
signs in and approves on the instance's real pages with a cookie jar (no test-only consent exists in the
server, in any build). It then lists the tools, calls `whoami`, revokes the grant and checks that the
token is refused. It needs node, npm and the npm registry; locally: `scripts/mcp-oauth-check.sh`. The
client ID metadata document path needs a public HTTPS URL and is covered by the harness tests
(`crates/cove-auth-web/tests/mcp_oauth.rs`) instead.

## Git LFS clients

The job `lfs-clients` (E19.6) runs the Git LFS client matrix: `crates/cove-test/tests/lfs_client.rs` drives the
real `git-lfs` over HTTP and SSH (track, push, clone, locks and a refused push) next to the protocol tests of
the other `lfs_*` test files. The matrix is the distribution's package and two pinned releases (3.4.1, 3.6.1),
`COVE_TEST_GIT_LFS` points at the program and `COVE_TEST_REQUIRE_CLIENTS=1` turns a missing client into a
failure. Locally the tests skip with a notice when `git-lfs` is not installed.

## Woodpecker end-to-end

`scripts/woodpecker-e2e.sh [binary]` (E12.5, CI job `woodpecker end-to-end`) starts the built server with a
bootstrap administrator who has a password, registers an OAuth2 application through the REST API, and runs
an unmodified Woodpecker server and agent in docker containers (host network, images pinned in the script
as `WOODPECKER_VERSION`). `scripts/woodpecker-e2e.py` (standard library only) signs in to Woodpecker through
ferabido-cove with a scripted browser, activates the repository, pushes with git, waits for the pipeline the
webhook started and reads the status Woodpecker reported. The pipeline sets `skip_clone`, so its step
containers do not need to reach the server. The server runs with `COVE_WEBHOOKS_ALLOWED_HOSTS` for the
loopback address. Needs docker, python3 and git. Everything that needs no container is a Rust test:
`cargo test -p cove-api --test woodpecker` replays the OAuth flow (no scope, no PKCE, Basic client
authentication) and the API calls of Woodpecker's Gitea driver. Move the Woodpecker version on purpose.

## End-to-end smoke suite

`scripts/e2e.sh [binary]` starts the built server on a temporary data directory and a free port, reads the
one-time setup token from the start banner (`setup  open ... token: ...`) and runs the Playwright suite in
`e2e/` (own `package.json` and lockfile, `@playwright/test` pinned) against it: first-run setup, sign-in,
sign-out, creating a repository and finding it on the dashboard, and the German texts with
`Accept-Language: de`. The flows run in order on one instance. It is CI only by design (the Rust build never
needs node) but works locally with node/npx: Chromium is installed into `~/.cache/ms-playwright`
(`PLAYWRIGHT_BROWSERS_PATH` overrides it); CI sets `E2E_INSTALL_DEPS=1` for `--with-deps`. Failures leave
screenshots and traces in `e2e/test-results`. Locators use roles and labels, so a page keeps working when
its markup changes; each web milestone adds its flows to `e2e/tests/`. Move the Playwright version on
purpose, like the toolchain.

## Running the checks locally

`just fmt`, `just clippy`, `just deny`, `just no-processes` and `just msrv` run the single checks. The
complete test suite is not run locally (ADR 0006); use `just test-one <crate> <filter>`.
