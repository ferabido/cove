# ADR 0001: Scope and compatibility

Status: accepted (owner, 2026-12-13)

## Context

The owner wants a clone of Gitea in Rust on the ferabido library, with a more modern interface, very fast and
very easy to set up. An earlier plan, ferabido-cove, aimed at a drop-in replacement: Gitea's database schema,
`app.ini` and frontend. That binds the project to Gitea's data model and pages and leaves no room for a
different interface or a simpler setup.

## Decision

ferabido-cove covers Gitea's feature set with its own data model, configuration and interfaces. It is
compatible where other software depends on it: git protocols, Gitea's REST API for the operations
implemented, Gitea's webhook payloads and OAuth2 paths, the act_runner protocol, package and LFS clients.
Moving from Gitea happens through an importer, not by starting on Gitea's data.

The REST API is the third interface and arrives in M27 and M28, after MCP and the web UI; until then CI
integration works through webhooks and MCP. The owner confirmed this order.

Features are delivered by importance ([01-features.md](../concept/01-features.md)); the long tail of Gitea
is planned but can be cut.

## Consequences

- Freedom in data model (repositories by id, shared fork storage), setup and interface design.
- Existing Gitea instances need a migration step; themes and custom templates do not carry over.
- The compatibility surfaces need contract tests against pinned Gitea versions.
