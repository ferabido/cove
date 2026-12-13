# ADR 0008: MCP protocol revision

Status: accepted (E03.2, 2026-12-13)

## Decision

The MCP server implements protocol revision **2025-11-25**, and only that one:

- It answers every `initialize` with `protocolVersion: "2025-11-25"`, whatever the client asked for. A
  client that cannot speak it ends the connection, as the specification provides. (`rmcp` refuses an
  `MCP-Protocol-Version` header naming a revision it does not know with 400.)
- Transport: streamable HTTP at `/mcp` in session mode (`initialize` opens a session with an
  `Mcp-Session-Id`; `DELETE` ends it; idle sessions close after `mcp.session_idle_secs`), and stdio
  (E03.6).
- Features used: tools (with `listChanged`), structured content with output schemas, tool annotations,
  server instructions, ping, cancellation, progress notifications and logging (`logging/setLevel`,
  `notifications/message`). Not used yet: resources, prompts, completion, sampling, tasks. Elicitation
  is used for confirmations once destructive tools arrive, when the client offers it.
- The constant is `cove_mcp::PROTOCOL_VERSION`; `rmcp` is pinned in the workspace `Cargo.toml`.

## Why

- The clients this forge is for speak 2025-11-25: Claude Code (2.1.341 sends it) and the MCP inspector
  (its SDK's latest revision). It is the newest revision with the `initialize` handshake, sessions, ping
  and logging.
- `rmcp` 3.13 also offers 2026-07-28. That revision drops `initialize` (stateless requests with their own
  metadata and `server/discover`), deprecates logging (SEP-2577) and removes ping for non-legacy requests.
  Serving it next to 2025-11-25 means two lifecycles in every test; none of the clients needs it yet.
- One revision keeps the conformance tests (E03.8) and the documented behaviour exact. Older revisions
  (2025-06-18 and before) lack structured tool output, which every tool here relies on.

## How to move to a newer revision

1. Check that the clients in use (Claude Code, the inspector, the IDE clients) speak it.
2. Change `PROTOCOL_VERSION` (and `SUPPORTED_VERSIONS` in `crates/cove-mcp/src/server.rs`) and update
   `rmcp` if needed. Keep the old revision in the supported list while clients move.
3. For 2026-07-28: toolset choice and the log level become per request instead of per session (the
   `Session` state of `cove-mcp` moves into request metadata), `notifications/tools/list_changed` becomes
   a subscription, ping and logging disappear (progress stays).
4. Run the conformance job (E03.8) and the MCP tests of every crate; update this ADR, the server
   instructions and docs/mcp/design.md.

## Consequences

A client that only speaks an older revision cannot connect. Moving revisions is a deliberate change with
its own issue, never a side effect of a dependency update.
