# ferabido-cove: working rules

A Gitea-class forge in Rust on the ferabido library: functions first, MCP first, then web UI, then REST.
Concept in `docs/concept/` (start with `00-overview.md`), decisions in `docs/adr/`, the plan in
`plan/plan.txt` and as GitHub milestones and issues. Language of code, comments, documentation, issues and
commit messages: English.

## Delivery and tests (ADR 0006) – the most important rule

- One milestone at a time, on a local branch `milestone/Mxx-<name>`.
- After writing something, run **only its targeted tests** (`cargo test -p <crate> <filter>`), plus
  `cargo fmt` and `cargo clippy` for the touched crates. Never run the complete suite locally.
- **Do not push** before every issue of the milestone is done. No work-in-progress branches, no draft pull
  requests, no manual CI runs.
- **GitHub Actions CI is disabled** (since 2026-12-16). A finished milestone is checked locally instead,
  one crate at a time (`cargo test -p <crate> -j 4`, never one workspace-wide run), plus build, fmt,
  clippy, doc, MSRV, cargo-deny, `scripts/check-no-processes.sh`, the plan check, the reference and config
  snapshots and `scripts/{mcp-conformance,mcp-oauth-check,e2e}.sh`. All green: push once, open one pull
  request `Mxx <title>` that closes its issues, rebase-merge, tag, close the milestone.
- Commit per issue: `E05.2: <what changed>` with `Refs #<issue>` in the body.
- Agents working in parallel commit locally in worktrees; the lead integrates. Agents never push.

## Order of work inside an issue (ADR 0003)

1. Service function in `cove-core` with permission check, validation, events and tests.
2. MCP tool in `cove-mcp` (follow `docs/mcp/design.md`), with a test through the MCP client of the harness.
3. Web page in `cove-web`, if the issue has one.
4. REST endpoint in `cove-api`, if the issue has one.

## Hard rules

- **No child processes.** The server never starts `git`, `ferabido` or any other program. If the ferabido library
  lacks something, do not work around it: it becomes an issue of epic E02 (work in the ferabido repository).
- **Interfaces hold no rules.** `cove-mcp`, `cove-web`, `cove-api`, `cove-transport` and the CLI depend on
  `cove-core` only: no SQL, no ferabido call, no permission decision. `cove-git` is the only crate that depends
  on ferabido; `cove-store` the only one with SQL.
- Every service takes an `Actor`. Private things answer "not found" to those without access.
- Every list is cursor-paginated and bounded. No unbounded history walk in a request; pass a `Cancel` and a
  deadline to library calls.
- Services return codes and structured data, never texts or HTML. Web texts exist in English and German.
- MCP: every tool has typed input and output, annotations, a test and a schema snapshot; destructive tools
  need confirmation; user-written content is returned as delimited data.
- Tests use the harness (`cove-test`): temporary data directory, random port, isolated `HOME`,
  `XDG_CONFIG_HOME`, `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL` inside the temporary directory. **No test
  may read or write the machine's git configuration.**
- No secrets in the repository, in logs or in tool results.
- `unsafe_code = forbid`. New dependencies must pass cargo-deny (no GPL, AGPL, LGPL).

## Provenance (ADR 0007)

- Do not read git's C sources. Behaviour comes from git's documentation and from experiments with the git
  program.
- Gitea, Gogs and act_runner (MIT) may be read; mark ported code and list it in THIRD-PARTY-NOTICES.md.
- Do not read Forgejo from v9 on (GPL) or other copyleft forges.

## ferabido

- From crates.io, pinned by exact version in the workspace `Cargo.toml`. A local `[patch]` override for work on both
  repositories is never committed.
- Library work (epic E02, milestones M01 and M05) happens in `~/Work/ferabido` under that repository's rules.
- Issues in the public ferabido repository are allowed when worded neutrally: the library function only, no
  mention of this private project.

## Plan files

- `plan/plan.txt` is the source. After a change: `python3 plan/create_issues.py --check` and
  `python3 plan/roadmap.py`.
- `plan/create_issues.py` creates what is not in `plan/created.json`. With `--sync` it rewrites title and
  body of existing issues from the plan, so change issue texts in `plan.txt`, never by hand on GitHub
  (comments are untouched).

## Architecture in brief

```
ferabido-cove (binary, CLI, wiring)
  interfaces:  cove-mcp   cove-web   cove-api   cove-transport (smart HTTP, SSH)
  functions:   cove-core  (services, Actor, permissions, events)
  foundations: cove-store (SQLite)   cove-git (ferabido library)   cove-jobs
  tests:       cove-test  (harness)
```

Benchmarks run on the workstation or on titan, never in CI.
