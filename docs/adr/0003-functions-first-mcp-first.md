# ADR 0003: Functions first, MCP first

Status: accepted (owner, 2026-12-13)

## Context

Classic forges are built around their web pages: handlers hold the rules, the API is a second
implementation of parts of them, and agents work through whatever the API happens to offer. The owner
decided that user interface and function are decoupled and that the first interface is an extensive MCP
tool set: MCP first, then the UI.

## Decision

1. **Service layer.** Every capability is a function in `cove-core`: it takes an actor and typed input,
   checks permission, validates, changes or reads state and returns typed output or a typed error. All
   business rules live there and only there.
2. **Interfaces are adapters.** `cove-mcp`, `cove-web`, `cove-api`, the git transport and the command line
   translate between their format and the services. They contain no SQL, no ferabido call and no rule. A test
   enforces the dependency direction and scans for violations.
3. **Order of interfaces.** For every feature: service, then MCP tools, then web pages, then REST
   endpoints. In phase 1 (M00–M18) the forge is built headless and is complete without a web UI; the web UI
   follows in phase 2 (M19–M25); the Gitea-compatible REST API in phase 3 (M27, M28). From M26 on a feature
   delivers its interfaces in this order inside one milestone.
4. **MCP is a product surface, not a wrapper.** Tools are designed for agents (task-oriented, bounded,
   typed, safe to retry, explicit about destruction), grouped into toolsets, covered by tests and schema
   snapshots, and frozen under a stability policy at 1.0 ([03-mcp.md](../concept/03-mcp.md)).
5. **The minimal exception.** OAuth for remote MCP clients needs a browser. M18 therefore ships two small
   self-contained pages, sign-in and consent, before the web UI exists.

## Consequences

- Nothing is implemented twice; a rule fixed in a service is fixed for every interface.
- The forge is useful for agents and automation long before it has pages (releases 0.1 and 0.2).
- People without an MCP client have only the command line until M19. This is accepted.
- The web UI and the REST API can be left out of a build.
- Scenario tests through MCP alone prove the claim (M17).
