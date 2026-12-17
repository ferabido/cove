# rgit-cove

A software forge in the class of Gitea, written in Rust. Every git operation runs in-process through the
[rgit](https://github.com/BaamStudios/rgit) library; no git program is installed or started. Functions and
interfaces are decoupled: everything the forge can do is a service function, the first interface to these
functions is an extensive **MCP server** for agents, the web UI comes second, a Gitea-compatible REST API
third. It is meant to be very fast and to run from one binary with no configuration.

Status: **M00, M02, M03, M04, M08, M10, M11, M12, M18, M19, M22, M31, M26, M33, M39, M41, M05, M06, M07, M13, M14, M20, M21, M23, M25, M16, M27, M15, M17, M09, M24, M28, M30, M29, M32, M36, M34, M35, M45, M43, M42, M40, M37, M38, M44, M48, M46, M47 and M49 done.** Users, organizations, repositories and issues are managed through MCP (streamable HTTP with OAuth 2.1 sign-in, and stdio), an admin command line and a web interface (setup, sign-in, dashboard, settings, issues); repositories are cloned, fetched and pushed over smart HTTP and SSH, served in process by the rgit library. The plan has 50 milestones, 24 epics and 329 issues.

## Directory

| Path | Content |
|---|---|
| `crates/rgit-cove/` | The binary `rgit-cove` and its library: command line, configuration, data directory, HTTP server core, wiring |
| `crates/cove-core/` | Services: every business rule as a command or query (from M02) |
| `crates/cove-store/` | Database access: SQLite, migrations, typed ids; the only crate with SQL |
| `crates/cove-git/` | Git operations through the rgit library; the only crate that depends on rgit |
| `crates/cove-jobs/` | Persistent job queue and scheduler (from M06) |
| `crates/cove-markup/` | Syntax highlighting and Markdown rendering: text in, safe HTML out (M22) |
| `crates/cove-transport/` | Smart HTTP and SSH git transport (from M03) |
| `crates/cove-mcp/` | The MCP server (from M04) |
| `crates/cove-api/` | The REST API: Gitea's `/api/v1`, a thin adapter over the services (from M27) |
| `crates/cove-test/` | Test harness: server in the test process, clients, fixtures |
| `docs/dev/` | Developer documentation: build, test policy, milestone workflow, CI, commit format |
| `docs/concept/` | The concept: goal, features by importance, architecture, MCP, git integration, web UI, compatibility, operations, security, testing and workflow, roadmap, risks |
| `docs/adr/` | Decision records |
| `plan/plan.txt` | Source of all milestones, epics and issues |
| `plan/create_issues.py` | Creates the GitHub milestones, labels, epics and sub-issues from the plan (`--check`, `--dry-run`) and updates their texts (`--sync`) |
| `plan/roadmap.py` | Generates `docs/concept/10-roadmap.md` from the plan |
| `plan/created.json` | Issue ids created on GitHub (state of `create_issues.py`) |
| `LICENSE` | MIT license |
| `PROVENANCE.md` | What may be read and ported (git, Gitea, Forgejo, ...) |
| `THIRD-PARTY-NOTICES.md` | Ported code with origin, license and copyright |
| `deny.toml` | cargo-deny: allowed licenses, advisories, sources |
| `justfile` | Common commands (`just` lists them) |
| `.github/` | The CI workflow (pull requests to `main` and manual dispatch only) |
| `scripts/` | Helper scripts, for example `check-no-processes.sh` |
| `ci/` | Data for CI checks, for example the allow-list of the no-process check |
| `CLAUDE.md` | Working rules for agents and contributors |

## REST API progress

<!-- api-progress:start -->
Gitea API 1.24.5 (`crates/cove-api/gitea/swagger.v1.json`), checked by `cargo test -p cove-api --test contract`:

| Operations of Gitea's description | Count |
|---|---|
| Implemented and checked against the schemas | 395 |
| of these, deliberately different (see `DIFFERENT` in the test) | 41 |
| Not applicable on purpose | 12 |
| Missing (not done yet) | 45 |
| Implemented and checked against the schemas | 380 |
| of these, deliberately different (see `DIFFERENT` in the test) | 34 |
| Not applicable on purpose | 7 |
| Missing (not done yet) | 65 |
| Total | 452 |
<!-- api-progress:end -->

## Documentation

Start with [docs/concept/00-overview.md](docs/concept/00-overview.md).

| Topic | Document |
|---|---|
| Quick start | [quick-start.md](docs/quick-start.md) |
| Install, container, backup, upgrade, proxies, monitoring | [docs/operations/](docs/operations/install.md) |
| Configuration and tool reference | [config.md](docs/config.md), [mcp/tools.md](docs/mcp/tools.md) |
| FAQ | [faq.md](docs/faq.md) |
| What is built first | [01-features.md](docs/concept/01-features.md) |
| How it is structured | [02-architecture.md](docs/concept/02-architecture.md) |
| The MCP server | [03-mcp.md](docs/concept/03-mcp.md) |
| What rgit still needs | [04-git-integration.md](docs/concept/04-git-integration.md) |
| How work is delivered and tested | [09-testing-and-workflow.md](docs/concept/09-testing-and-workflow.md) |
| Milestones and issues | [10-roadmap.md](docs/concept/10-roadmap.md) |
| Risks and decisions | [11-risks-and-open-questions.md](docs/concept/11-risks-and-open-questions.md) |

## Workflow in one paragraph

One milestone at a time. While writing a function, only its own tests are run locally. When all issues of
the milestone are done, the milestone branch is pushed once as one pull request; CI runs the complete
suite; when it is green the milestone is merged and the next one begins.
