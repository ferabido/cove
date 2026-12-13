# 05 – Web UI

The web UI is the second interface ([ADR 0003](../adr/0003-functions-first-mcp-first.md)). It starts in M19,
when the forge already works headless, and it adds no function: every page renders the result of a service
and every form calls a command that an MCP tool calls too. The server builds and runs without it.

## Character

Modern, calm and fast: dense where people read code, generous where they write; one accent colour; no
decoration that costs time. Light and dark themes follow the system and can be fixed per user. It works on a
phone, with a keyboard alone and with a screen reader.

## Technique ([ADR 0005](../adr/0005-web-ui.md), proposed)

| Topic | Choice |
|---|---|
| Rendering | On the server with compiled templates (askama); HTML is streamed for long pages |
| Scripts | ES modules without a bundler; a small runtime for enhancement: form submission, fragment swap, deferred fragments, prefetch on hover, view transitions |
| Without JavaScript | Every core flow works; scripts only improve it |
| Styles | Design tokens as CSS custom properties, component classes, no framework |
| Build | None for the frontend. Assets are embedded in the binary with content-hash names, precompressed, cached as immutable |
| Editor | CodeMirror 6 as a prebuilt, vendored bundle, loaded only on editing pages |
| Highlighting | On the server, cached by blob id; engine decided by measurement in M20 (tree-sitter-highlight or syntect) |
| Markdown | comrak with GitHub-flavoured extensions, sanitized by an allow-list, cached by blob id |
| Languages | English and German from the first page; catalogues compiled in; a check keeps them complete |
| Live updates | Server-sent events where needed (job logs, pull request updates) |

## Rules

1. `rgs-web` depends on `rgs-core` only. No SQL, no rgit call, no permission decision in a handler or a
   template. A test enforces it.
2. Every user-visible text comes from the catalogues. Services return error codes, never texts.
3. A page states its budget (server time, queries, response size); the budget is tested.
4. All state that matters is in the URL: filters, sorting, pages, tabs, line ranges.
5. Content security policy without inline script; user content is sandboxed
   ([08](08-security.md)).

## Pages by milestone

| Milestone | Pages |
|---|---|
| M19 | Design system, layout, sign-in, first-run setup, registration, dashboard, new repository, user settings, error pages |
| M20 | Repository home, directory, file view, raw, ref switcher, clone widget, language bar |
| M21 | Commits, commit, diff (unified and split), branches, tags, blame, compare |
| M22 | Issue list, issue, Markdown editor, labels, milestones, "your issues" |
| M23 | New pull request, pull request, merge box, inline review, lists |
| M24 | Profiles, explore, organizations, teams, repository settings |
| M25 | Admin panel, instance settings, jobs and system |
| M26– | Inbox, releases, editor, account security, search, command palette and the pages of each later feature |

## Budgets

Core style under 30 KB and script under 20 KB compressed; no web fonts; a code page is one HTML response
plus cached assets. Navigation between two files of a repository feels instant (measured in the end-to-end
suite, M32). Server time of a page is the service time plus about 3 ms.
