# 03 – The MCP server

The Model Context Protocol server is the first interface of ferabido-cove
([ADR 0003](../adr/0003-functions-first-mcp-first.md)). The aim is an extensive tool set with which an agent
can operate the whole forge: set it up, host code, read and change code without cloning, track issues, open,
review and merge pull requests, and administer the instance. The web UI arrives later and adds no function.

The protocol revision is pinned in an ADR when M04 starts (the current revision at that time); the server is
built on the official Rust SDK (`rmcp`).

## Transports

| Transport | Use |
|---|---|
| Streamable HTTP at `/mcp` | The normal case: local and remote clients connect to the running server |
| stdio, `ferabido-cove mcp --url <server>/mcp --token-file <file>` | A bridge for clients that only start local processes: relays every message to the HTTP endpoint, keeps the session, opens a new one when the server lost it |
| stdio, `ferabido-cove mcp --local` | Administrator session of the instance on the same machine, as `System`: through the control socket of a running instance, or in the command's own process on a stopped one; no token needed, permissions of the operating system user |

Ready-made configurations for Claude Code, Claude Desktop and other clients: [docs/mcp/clients.md](../mcp/clients.md)
(checked by a test against the command line).

## Authorization

| Milestone | Mechanism |
|---|---|
| M04 | Bearer access tokens. Scopes decide which tools exist for the connection. A token can be read-only and can be restricted to listed repositories |
| M18 | OAuth 2.1 as the MCP specification describes it for protected servers: protected resource metadata, authorization server metadata, client registration, PKCE, resource indicators, audience checks. Sign-in and consent happen on two minimal built-in pages, so this works before the web UI exists |

The consent page names the scopes and, if chosen, the repositories. Grants can be listed and revoked.
Every tool call is written to the tool call trail (M04), which becomes part of the audit log (M31).

### M04: bearer tokens on the endpoint

- `Authorization: Bearer <access token>` on every request. A token's scopes decide which tools exist for the
  connection (listed and callable; `docs/mcp/design.md`, "Scopes"); `tools/call` checks again, and the
  services decide every call. A read-only token never sees a tool that mutates. A token restricted to
  repositories gets "not found" for every other repository, public or private, exactly like a repository
  that does not exist, and lists show only its repositories.
- **Anonymous connections** are allowed only while the instance does not require signing in
  (`require_sign_in`, off by default): they see the read tools on public data, and the services show them
  public things only. When the instance requires signing in, a request without a token is refused with
  `401`; an open anonymous session is refused from the moment the setting changes. Reason: anonymous
  visitors may browse public repositories on the web too, and a client that wants more has to bring a token
  anyway; where nothing is public, an early `401` with a challenge is clearer than every tool answering
  `unauthenticated`.
- Every `401` carries `WWW-Authenticate: Bearer resource_metadata="<base URL>/.well-known/oauth-protected-resource"`
  (with `error="invalid_token"` for an unknown, expired or revoked token). That URL, and the same path
  followed by `/mcp`, serve the protected resource metadata of RFC 9728 as the MCP authorization
  specification (revision 2025-11-25) describes it: `resource` (the MCP URL from the base URL),
  `bearer_methods_supported: ["header"]` and `scopes_supported` (`all`, `read:` and `write:` of Gitea's
  categories). It names no authorization server yet; M18 adds them.
- A session belongs to the credentials that opened it: a request on it with another token, or without one,
  is answered `404` like an unknown session, so a leaked session id is worth nothing without the token.
- stdio with `--local` acts as `System` (all tools); the bridge with `--token-file` uses the token like any
  HTTP client.

## Toolsets

A long tool list costs every client context and makes tool choice worse. Tools are therefore grouped, the
default list is chosen by the instance, and a client can add toolsets when it needs them (`list_toolsets`, `enable_toolset`,
or a query parameter on the URL).

| Toolset | Tools (selection) | Milestone |
|---|---|---|
| `instance` | `get_instance`, `whoami`, `list_toolsets`, `enable_toolset`, `disable_toolset` | M04 |
| `users` | create, list, get, disable users; issue and revoke tokens; SSH keys | M04, M08 |
| `repositories` | create, list, get, update, delete; collaborators, settings, deploy keys, forks; `search_repositories` | M04, M10, M15 |
| `code` | `list_directory`, `find_files`, `read_file`, `search_code`, `list_branches`, `list_tags`, `list_commits`, `get_commit`, `get_diff`, `compare_refs`, `blame_file` | M06 |
| `code-write` | `commit_files`, `apply_patch`, `create_branch`, `delete_branch`, `create_tag`, `delete_tag` | M07 |
| `organizations` | organizations, teams, members, transfers | M11 |
| `issues` | `list_issues`, `search_issues`, `get_issue`, `create_issue`, `update_issue`, `comment_on_issue`, labels, milestones, assignees | M12 |
| `pull-requests` | `list_pull_requests`, `get_pull_request`, `get_pull_request_diff`, `create_pull_request`, `merge_pull_request`, ... | M13 |
| `reviews` | `start_review`, `add_review_comment`, `submit_review`, `list_review_threads`, `resolve_thread`, `request_reviewers` | M14 |
| `integrations` | webhooks, deliveries, commit statuses, `list_events` | M16 |
| `protection` | branch and tag protection rules, "why would this push be refused" | M17 |
| `admin` | settings, jobs, maintenance, backup, doctor, logs, tool call trail | M09 |
| later | notifications, releases, search, wiki, projects, actions, packages | M26– |

**Choosing toolsets (M04, E03.21).** A new session starts with the toolsets of the instance setting
`mcp_default_toolsets`; administrators change it through the `update_instance_settings` tool or the admin
settings page, and it applies to sessions opened afterwards. The built-in default, decided by the owner, is
`instance`, `repositories`, `code` and `pulls`: the default list then costs about 36,000 tokens and has to
stay under 45,000 (`DEFAULT_TOOL_LIST_TOKENS`, checked by a test; an administrator who chooses more toolsets
watches the size). `instance` holds the discovery tools and is always on. A client asks for its own choice
when it connects, with the query parameter `toolsets` or the header `X-MCP-Toolsets` (both together add up):
`/mcp?toolsets=repositories,users`. Names are separated by commas; `all` stands for every toolset and
`default` for the instance's default ones. An
unknown name is refused with `400` and the list of toolsets. During a session `list_toolsets` describes every
toolset (enabled or not, and how many of its tools the connection's token may use), `enable_toolset` and
`disable_toolset` change the session's list and announce it with `notifications/tools/list_changed`. They
change only the session, never the forge, so they need no scope and are read tools: read-only and
anonymous connections use them too.

Beside tools the server offers **resources** (files and directories at a revision,
`cove://{owner}/{repo}/{ref}/{path}`, with subscriptions from M16) and **prompts** for common workflows
(review a pull request, triage issues, summarize a repository, draft release notes; M14).

## Tool design rules

The full guide is written in M04 (`docs/mcp/design.md`); every tool issue follows it.

1. **Task-oriented, not a mirror of REST.** `commit_files` takes several file changes and returns the commit;
   `get_pull_request` returns state, mergeability and checks in one result.
2. **Bounded results.** Every result has a size budget. Lists return cursors; files return line ranges;
   diffs return statistics first and patches per file on request. A truncated result says how to get more.
3. **Structured and readable.** Results carry structured content with an output schema and a compact text
   form. Ids, names and URLs in results are stable and can be passed to other tools unchanged.
4. **Typed and discoverable.** Input and output schemas are generated from Rust types; annotations mark
   read-only, destructive and idempotent tools; descriptions say when to use a tool and when not.
5. **Destructive actions need confirmation**: an explicit argument, or an elicitation when the client
   supports it. Deletions have a grace period where the service offers one.
6. **Errors help.** A tool error says what is wrong, which argument caused it and what to do next. "Not
   found" and "not allowed to see" are the same answer.
7. **Untrusted content stays data.** File contents, issue texts and commit messages are written by anyone.
   They are returned in clearly delimited fields and never inside instructions or descriptions.
8. **Idempotency.** Mutating tools accept an idempotency key; a repeated call returns the first result.
9. **Stability.** Schemas are snapshotted; a breaking change fails the test and needs a decision. The
   surface is frozen under a versioning policy at 1.0 (M49).

## Tests

- Every tool is called by at least one test through a real MCP client in the harness.
- Schema snapshots detect changes; the generated reference (`docs/mcp/tools.md`) is checked for drift.
- The MCP inspector's command line checks run against the built server in CI.
- Scenario tests drive whole workflows through MCP alone (M17): from bootstrap to a protected, reviewed
  merge that closes an issue. They are the acceptance test of "MCP first".
- Budgets: size of the default tool list and of typical results, measured in tokens (M06, M49).
