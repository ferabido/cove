# ADR 0011: Interactive views in MCP clients (evaluation)

Status: accepted, no prototype (E03.19, 2026-12-17)

## Decision

ferabido-cove does **not** ship interactive MCP views (the "MCP Apps" extension: tools that point to `ui://`
resources which a client renders in a sandboxed frame) in 1.0. The tools keep returning structured data and
delimited text; the web UI is the interactive surface for diff review and boards. The question is reopened
when the conditions under "Reopen when" hold.

## What was evaluated

- The server speaks protocol revision 2025-11-25 only (ADR 0008). That revision has no UI feature. Interactive
  views are an optional **extension** negotiated through `capabilities.extensions` during `initialize`: a tool
  declares `_meta.ui.resourceUri`, the server serves the HTML as a `resources/read` of a `ui://` URI, and the
  client renders it in a sandboxed iframe that talks back to the host over `postMessage`.
- This server uses neither resources nor the extension capability today (ADR 0008, "Not used yet"). The
  extension would add resources (list, read, templates), a second output channel for every tool that has a
  view, and a content security policy for the HTML.
- Clients: the extension is implemented in a few chat clients and some IDE hosts; Claude Code (the main
  client of this project, 2.1.341) is a terminal program and renders no frames; the MCP inspector does not
  render them either. The audience that benefits today is small.
- Security: a view is HTML written by the server that shows user content (diffs, comments). It would need the
  same escaping and delimiting rules as `Untrusted` tool output, plus a CSP forbidding network access, and a
  rule that the view can only call tools the user has already allowed. That is a new review surface for the 1.0
  hardening milestone (M49), for a feature few clients show.
- Value: a diff view and a board in a frame duplicate the web UI (`/-/...` pages) that a human can open in a
  browser from a link the tool already returns (`html_url`). Agents, the main users of MCP here, gain nothing
  from a rendered view.

## Consequences

- No `ui://` resources, no `resources` capability, no extension capability. The frozen 1.0 surface (E03.20)
  stays smaller.
- Tools that return something a person should look at already carry the web URL; this is the documented way
  to "open the view" from a client.
- Nothing is lost by waiting: a view can be added later as new resources and `_meta` on existing tools without
  changing any input or output schema.

## Reopen when

- the extension is part of a released protocol revision (or Claude Code and the inspector render it), and
- the 2026-07-28 revision work (ADR 0008, "How to move to a newer revision") has been done, so resources and
  the extension are added once, and
- there is a concrete need that the web page does not meet (for example a review inside an IDE host).

A prototype would be a read-only diff view for `get_pull_request_diff`: a resource `ui://cove/diff` rendering
the structured diff the tool already returns, with a CSP of `default-src 'none'; style-src 'unsafe-inline'`.
