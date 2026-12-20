# 00 – Overview

Status: 2026-12-13, planning. All decisions below were set or confirmed by the owner on that day.

## Goal

ferabido-cove is a software forge in the class of Gitea, written in Rust. It differs from Gitea in four ways:

1. **git is a library.** Every git operation is a call into the [ferabido](https://github.com/ferabido/ferabido)
   library inside the server process. No `git` (or `ferabido`) program is installed or started.
2. **Functions and interfaces are decoupled, MCP first.** Every capability is a service function. The first
   and most complete interface to these functions is a Model Context Protocol server, so agents can operate
   the whole forge. The web UI is the second interface, the Gitea-compatible REST API the third. No
   interface contains business rules.
3. **Very fast.** Results are computed in-process, bounded, streamed and cached by object id; every service
   and page has a budget that is tested.
4. **Very easy to run.** One static binary, no configuration needed, one data directory, an embedded
   database. Nothing else has to be installed: no git, no database server, no cache, no Node.js, no OpenSSH.

It is a clone of Gitea in scope, not a drop-in replacement: the data model, the configuration and the pages
are its own. Compatibility is kept where an ecosystem depends on it ([06](06-rest-api-and-compatibility.md)):
git protocols, Gitea's REST API for the operations implemented, Gitea's webhook payloads, the act_runner
protocol, and an importer for whole Gitea instances.

## Principles

| Principle | Consequence |
|---|---|
| Functions first | A feature is done in this order: service in `cove-core` with permission checks and tests, MCP tools, web page, REST endpoint. A test proves the interface crates hold no SQL and no ferabido call. |
| MCP first | The forge is complete and operable without the web UI (versions 0.1 and 0.2 are headless). Tools are designed for agents: task-oriented, bounded results, clear confirmation rules, scoped tokens. |
| One process, no helpers | No child processes (one documented, opt-in exception: custom hook scripts), no external services. |
| Bounded work | Cursor pagination everywhere, no unbounded history walks in a request, time budgets with `Cancel`, result size budgets. |
| Cache what cannot change | Everything derived from an object id (highlighted blobs, rendered Markdown, diffs, last-commit maps, archives) is cached without invalidation logic. |
| Safe by default | Registration closed, private by default where it matters, strict content security policy, tokens hashed, destructive tools need confirmation. |
| Small milestones | One milestone is developed locally, pushed once and tested completely in CI before the next begins ([09](09-testing-and-workflow.md)). |

## Non-goals

- Reading Gitea's database, `app.ini` or data directory in place (there is an importer instead).
- Reusing Gitea's templates or frontend.
- PAM authentication (needs a C library), MSSQL and MySQL as databases.
- Federation (ActivityPub), until a decision record says otherwise.
- A hosted multi-tenant service. The supported topology is one process with one data directory;
  PostgreSQL and S3 are options for large instances (M47).

## Decisions

| ADR | Decision | Status |
|---|---|---|
| [0001](../adr/0001-scope-and-compatibility.md) | A Gitea-class forge with its own data model; compatible at the protocol and API level, not drop-in | accepted (owner) |
| [0002](../adr/0002-git-through-the-ferabido-library.md) | git only through the ferabido library, in-process | accepted (owner) |
| [0003](../adr/0003-functions-first-mcp-first.md) | Service layer; MCP first, web UI second, REST third | accepted (owner) |
| [0004](../adr/0004-stack.md) | tokio, axum, SQLite through sqlx, one binary | accepted (owner) |
| [0005](../adr/0005-web-ui.md) | Server-rendered pages with small scripts, no frontend build step | accepted (owner) |
| [0006](../adr/0006-delivery-and-test-policy.md) | One milestone at a time; targeted local tests; complete suite in CI on the milestone pull request | accepted (owner) |
| [0007](../adr/0007-naming-and-provenance.md) | Name `ferabido-cove`, crates `cove-*`; Gitea may be read, Forgejo from v9 may not | accepted (owner) |

## Plan

50 milestones in three phases, 24 epics, 329 issues: [10-roadmap.md](10-roadmap.md), generated from
`plan/plan.txt`.

| Phase | Milestones | Result |
|---|---|---|
| 1 Headless forge, MCP first | M00–M18 | 0.1 headless git server with MCP (M09), 0.2 headless team forge (M17), OAuth for remote MCP clients (M18) |
| 2 Web UI | M19–M25 | 0.3 forge with its web UI |
| 3 Further features | M26–M49 | notifications, REST API and CI integration, releases, security, search, wiki, mirrors, migration, LFS, Actions, packages, 1.0 |

## Chapters

| File | Content |
|---|---|
| [01-features.md](01-features.md) | Gitea's features ranked by importance, with the milestone of each |
| [02-architecture.md](02-architecture.md) | Crates, service layer, request paths, storage, caches, budgets |
| [03-mcp.md](03-mcp.md) | The MCP server: transports, authorization, toolsets, tool design |
| [04-git-integration.md](04-git-integration.md) | git through the ferabido library; what the library still needs |
| [05-web-ui.md](05-web-ui.md) | The web UI as a thin adapter; design system and techniques |
| [06-rest-api-and-compatibility.md](06-rest-api-and-compatibility.md) | REST API, webhooks, URLs, import |
| [07-setup-and-operations.md](07-setup-and-operations.md) | First start, configuration, data directory, backup, upgrade |
| [08-security.md](08-security.md) | Security model, including the agent interface |
| [09-testing-and-workflow.md](09-testing-and-workflow.md) | Test layers, the milestone workflow, CI |
| [10-roadmap.md](10-roadmap.md) | Milestones, issues and epics (generated) |
| [11-risks-and-open-questions.md](11-risks-and-open-questions.md) | Risks, the owner's decisions and what is decided later |

## Related

[ferabido-cove-dropin](https://github.com/ferabido/cove-dropin) (archived) is the earlier plan of
2026-12-03 under the same name: a drop-in replacement of Gitea with Gitea's schema and frontend. This
project takes the opposite approach in those two points. The inventory of Gitea v1.27.3 in that repository
(routes, API operations, tables, git call sites) remains a useful reference.
