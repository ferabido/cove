# ADR 0005: Web UI technique

Status: accepted (owner, 2026-12-13)

## Context

The web UI is the second interface ([ADR 0003](0003-functions-first-mcp-first.md)) and starts in M19. It
should feel more modern than Gitea's and be very fast, and the project should stay easy to build.

Gitea itself is rendered on the server (Go templates) with JavaScript on top: Fomantic UI, remains of
jQuery, single Vue components and htmx. It needs Node.js to build. ferabido-cove keeps that basic architecture
and drops the heavy toolchain.

## Decision

Pages are rendered on the server from compiled templates (askama) and enhanced by small ES modules:
fragment swaps, deferred fragments, prefetch, view transitions. No single-page application, no CSS
framework, no bundler, no Node.js in the build. Assets are embedded in the binary. The design system is a
set of design tokens and component classes with light and dark themes. English and German from the first
page. CodeMirror 6 is vendored as a prebuilt bundle for editing pages only.

The owner chose this over two alternatives: server-rendered pages with framework components for complex
parts (brings a Node.js build), and a client-side application. The client-side application was rejected: it needs a second
toolchain, is slower to first content on code pages and duplicates state handling. The service layer makes
the server-rendered pages thin anyway.

The syntax highlighting engine is chosen by measurement in M20 and recorded in a further ADR.

## Consequences

- `cargo build` is the whole build; pages work without JavaScript.
- Rich interactions (boards, review, editor) need careful progressive enhancement.
- The decision is isolated: `cove-web` can be replaced or complemented by another client without touching
  the services.
