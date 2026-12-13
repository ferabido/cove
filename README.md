# rgit-cove

A software forge in the class of Gitea, written in Rust. Every git operation runs in-process through the
[rgit](https://github.com/BaamStudios/rgit) library; no git program is installed or started. Functions and
interfaces are decoupled: everything the forge can do is a service function, the first interface to these
functions is an extensive **MCP server** for agents, the web UI comes second, a Gitea-compatible REST API
third. It is meant to be very fast and to run from one binary with no configuration.

Status: **planning**. There is no code yet. The plan has 50 milestones, 24 epics and 329 issues; work
starts with milestone M00.

## Directory

| Path | Content |
|---|---|
| `docs/concept/` | The concept: goal, features by importance, architecture, MCP, git integration, web UI, compatibility, operations, security, testing and workflow, roadmap, risks |
| `docs/adr/` | Decision records |
| `plan/plan.txt` | Source of all milestones, epics and issues |
| `plan/create_issues.py` | Creates the GitHub milestones, labels, epics and sub-issues from the plan (`--check`, `--dry-run`) and updates their texts (`--sync`) |
| `plan/roadmap.py` | Generates `docs/concept/10-roadmap.md` from the plan |
| `plan/created.json` | Issue ids created on GitHub (state of `create_issues.py`) |
| `CLAUDE.md` | Working rules for agents and contributors |

The Cargo workspace (`crates/cove-*`, binary `rgit-cove`) is created by the first milestone.

## Documentation

Start with [docs/concept/00-overview.md](docs/concept/00-overview.md).

| Topic | Document |
|---|---|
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
