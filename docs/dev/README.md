# Developer documentation

Working rules for contributors and agents. The short version of the rules is in
[CLAUDE.md](../../CLAUDE.md); the decisions behind them are in [docs/adr/](../adr/).

## Index

| Document | Content |
|---|---|
| [ci.md](ci.md) | The CI workflow, its jobs, the no-process check and its allow-list |
| [testing.md](testing.md) | The test harness `cove-test`: server in the test process, clients, fixtures |
| [protection.md](protection.md) | Branch and tag protection rules, the one check for pushes and services, merge blockers, override |
| [actions.md](actions.md) | Actions: runner protocol, workflow planning, runs, logs, checks, job tokens |
| [hooks.md](hooks.md) | Webhooks, their delivery jobs, payloads, SSRF guard; commit statuses |
| [mirrors.md](mirrors.md) | Import by URL, pull and push mirrors, adopting repositories: rules, jobs, secrets, SSRF guard |
| [lfs.md](lfs.md) | Git LFS: batch API, SSH, locks, code services, mirrors |
| [storage.md](storage.md) | Object storage: local and S3 back ends, pre-signed downloads, migration |
| [transport.md](transport.md) | The library's pluggable transport connector, the SSH client, what the transfers guarantee |
| [event-feed.md](event-feed.md) | The event feed and resource subscriptions |
| [api.md](api.md) | The REST API: crate layout, conventions, differences from Gitea, the contract check |
| [database.md](database.md) | The database: migrations, typed ids, test databases |
| [services.md](services.md) | The service layer: `Ctx`, `Actor` and scopes, permissions, errors, pagination, events |
| [projects.md](projects.md) | Projects and boards: the service API for boards, versions, ordering |
| [notifications.md](notifications.md) | Watching, subscriptions and the inbox: who is notified, the event to entry flow, the hook for e-mail |
| [auth-sources.md](auth-sources.md) | Authentication sources: OpenID Connect and OAuth2 sign-in, the sources framework, the instance key, the extension points of LDAP and SMTP |
| [mail.md](mail.md) | Outgoing e-mail: the mailer, the `mail.send` job, notification and account mails, templates, the SMTP sink of the tests |
| [closing-keywords.md](closing-keywords.md) | Commits that close or mention issues: keywords, the push job, permissions, idempotency, the scan cap |
| [ferabido.md](ferabido.md) | The ferabido library: pinned version from crates.io, local override for work on both repositories |
| [web.md](web.md) | The web UI: templates, assets, the enhancement runtime, security headers, adding a page |
| [markup.md](markup.md) | `cove-markup`: syntax highlighting, Markdown rendering, the sanitizer, the reference hook |
| [wiki.md](wiki.md) | The wiki of a repository: a second git repository, page names, wiki links, services, git access |
| [git.md](git.md) | git in the server: executor, deadlines and cancellation, repository cache, path layout, rules for services |
| [operations.md](operations.md) | Backup, maintenance, doctor, HTTPS, metrics, service unit, administration tools |
| [benchmarks.md](benchmarks.md) | The benchmark against Gitea: harness, rules, how to run |
| [signing.md](signing.md) | Signed commits: signing keys, in-process verification (OpenPGP, SSH), trust models, instance signing, require-signed-commits |
| [ssh-keys.md](ssh-keys.md) | SSH public keys: accepted types, fingerprints, one key per instance, the lookup for the SSH server |
| [reverse-proxy-auth.md](reverse-proxy-auth.md) | Reverse-proxy authentication: the trusted header, who is believed, sessions, account creation, where it does not apply |
| [../integrations.md](../integrations.md) | Connecting CI servers and bots (Woodpecker, Jenkins, Drone, Renovate): what was tested |
| [../config.md](../config.md) | The configuration reference (generated) |
| [../../PROVENANCE.md](../../PROVENANCE.md) | What may be read and ported |
| [../../THIRD-PARTY-NOTICES.md](../../THIRD-PARTY-NOTICES.md) | Ported code and its licenses |
| [../concept/09-testing-and-workflow.md](../concept/09-testing-and-workflow.md) | The workflow in full |

## Build and run

The toolchain of `rust-toolchain.toml` (Rust 1.100.1, which rustup installs on first use; the minimum supported version, 1.94, is `rust-version` in `Cargo.toml` and checked by CI), edition 2024. The common commands are in
the `justfile` (`just` lists them); each is a plain `cargo` call.

```
just build                 # cargo build --workspace
just run                   # cargo run -p ferabido-cove --
```

Needs only a Rust toolchain: no git program is required to run the server. For `just deny` install
`cargo-deny`; `just msrv` needs `rustup toolchain install 1.94`.

## Test policy (ADR 0006)

- **Locally, only what was just written is tested:** `just test-one <crate> <filter>`, which is
  `cargo test -p <crate> <filter>`. Before a commit: `cargo fmt` (`just fmt`) and `just clippy <crate>` for
  every touched crate.
- **The complete suite never runs on the workstation.** It runs in CI, on the milestone pull request.
- Tests use the harness (`cove-test`): temporary data directory, random port, isolated `HOME` and
  `XDG_CONFIG_HOME`, `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL` inside the temporary directory. No test
  reads or writes the machine's git configuration.
- Tests inside `src/` start no programs; tests that need git or ferabido clients live in `tests/` or in
  `cove-test` ([ci.md](ci.md)).
- Benchmarks run on the workstation or on titan, never in CI.

## Milestone workflow

1. One milestone at a time, on a local branch `milestone/Mxx-<name>`.
2. Work the issues in dependency order. After each, run its targeted tests and commit locally.
3. **Do not push** before every issue of the milestone is done: no work-in-progress branches, no draft pull
   requests, no manual CI runs. A plain push starts no CI anyway.
4. Milestone complete: push once and open one pull request `Mxx <title>` whose body has `Closes #<n>` for
   every issue. CI runs the complete suite ([ci.md](ci.md)).
5. Red: read the whole run, fix all failures locally with targeted tests, push once. Green: rebase-merge, tag,
   close the milestone.

Agents working in parallel commit locally in worktrees; the lead integrates their commits. Agents never push.

## Order of work inside an issue (ADR 0003)

1. **Service** function in `cove-core`: permission check, validation, events, tests.
2. **MCP tool** in `cove-mcp` (see `docs/mcp/design.md`), tested through the MCP client of the harness.
3. **Page** in `cove-web`, if the issue has one.
4. **REST endpoint** in `cove-api`, if the issue has one.

Interfaces hold no rules: they call `cove-core` only.

## Commit messages

One commit per issue, subject `E05.2: <what changed>` (epic and issue number of the plan, imperative, no
trailing period), and `Refs #<issue>` in the body:

```
E05.2: Repository service

Create, get, list and delete with permission checks and events.

Refs #123
```

Language of code, comments, documentation and commit messages: English.

## Documentation that is generated

`just docs` regenerates generated documentation: it runs
`COVE_DEV_UPDATE_DOCS=1 cargo test -p ferabido-cove --test config_docs`, which rewrites `docs/config.md` from the
configuration schema. Without the variable the same test fails when the file is out of date. Commit the
regenerated files with the change that caused them.
