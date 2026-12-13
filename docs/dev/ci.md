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
| `deny` | `cargo deny check licenses advisories bans sources` with `deny.toml` | GPL/AGPL/LGPL or unlisted license, advisory, banned crate, unknown source |
| `msrv` | `cargo check --workspace` on Rust 1.94 | the code needs a newer compiler than `rust-version` |
| `no-processes` | `scripts/check-no-processes.sh` | server code starts a program (see below) |

The toolchain is pinned in `rust-toolchain.toml` (Rust 1.100.1) and in the workflow, so a new Rust release
cannot turn a run red with a new lint or deprecation; move both together and on purpose. The `msrv` job
checks the minimum supported version with `cargo +1.94`, which wins over the file.

`RUSTFLAGS=-D warnings` is set for all jobs. The build cache is Swatinem/rust-cache, keyed by the
toolchain, the `Cargo.lock` and the job name. When the MSRV changes, change `rust-version` in `Cargo.toml`
and the toolchain in the `msrv` job together.

Later milestones extend this workflow (documentation drift, MCP conformance, client matrices, end-to-end and
container tests). Benchmarks never run in CI.

## The no-process check

The server never starts `git`, `rgit` or any other program (CLAUDE.md). `scripts/check-no-processes.sh`
scans `crates/*/src/**/*.rs` and `crates/*/build.rs` of every crate except `cove-test` for:
`std::process::Command` and `process::Command` (also inside `use` groups), `Command::new`,
`tokio::process`, `std::os::unix::process`, calls of `fork`, `vfork`, `exec*`, `posix_spawn*`, and the crates
`duct`, `subprocess` and `xshell`. Lines that are only a `//` comment are ignored.

Policy:

- `crates/cove-test` is not scanned: the harness may start git and rgit clients for tests.
- `crates/*/tests/` is not scanned: integration tests may use the harness clients.
- Unit tests inside `src/` must not start programs either. A test that needs a client lives in a `tests/`
  directory or in `cove-test`.
- If the rgit library lacks something, do not work around it with a program: open an issue of epic E02.

Run it locally with `just no-processes` or `scripts/check-no-processes.sh`.

### Exceptions

`ci/process-allowlist.txt` lists documented exceptions, one per line:

```
crates/cove-foo/src/bar.rs:Command::new("tool")  # why this is unavoidable
```

The part before `#` is a repository-relative path, a colon, and a fixed string that must occur on the
offending line. The reason after `#` is mandatory; an entry without one makes the script fail. The list is
empty and an entry needs the owner's agreement.

## Running the checks locally

`just fmt`, `just clippy`, `just deny`, `just no-processes` and `just msrv` run the single checks. The
complete test suite is not run locally (ADR 0006); use `just test-one <crate> <filter>`.
