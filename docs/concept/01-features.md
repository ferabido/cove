# 01 – Features by importance

The feature set is Gitea's (reference: v1.27.x). This chapter ranks it and names the milestone in which each
feature arrives. The rank answers one question: *what does a self-hosted forge need first to be useful?*
Dependencies sometimes force a different order (the library work in M01 and M05, for example); where they
do, the roadmap says so.

Each feature is delivered function first: as a service, then as MCP tools, then as web pages, then as REST
endpoints ([ADR 0003](../adr/0003-functions-first-mcp-first.md)). In phase 1 the columns "MCP" and "Web"
are different milestones; from M26 on they are one.

## Tier 1 – without these it is not a git server

| # | Feature | Service and MCP | Web | REST |
|---:|---|---|---|---|
| 1 | Start with zero configuration, embedded database, one data directory | M00 | – | – |
| 2 | Accounts, administrator bootstrap, scoped access tokens | M02 | M19 | M27 |
| 3 | Repositories: create, list, delete, public or private | M03, M04 | M19 | M27 |
| 4 | Clone, fetch and push over HTTP (in-process, no git binary) | M01, M03 | – | – |
| 5 | MCP server: transports, token authentication, toolsets | M04 | – | – |
| 6 | Read code: trees, files, history, diffs, blame, compare, search | M05, M06 | M20, M21 | M27 |
| 7 | Write code without cloning: commits, patches, branches, tags | M05, M07 | M30 | M27 |
| 8 | SSH keys and git over SSH (built-in server) | M08 | M19 | M27 |
| 9 | Packaging, HTTPS, backup, upgrade safety, maintenance, metrics | M09 | M25 | – |

## Tier 2 – what a team needs

| # | Feature | Service and MCP | Web | REST |
|---:|---|---|---|---|
| 10 | Permissions: roles, collaborators, internal visibility, deploy keys | M10 | M24 | M28 |
| 11 | Organizations and teams, repository transfer | M11 | M24 | M28 |
| 12 | Issues: comments, labels, milestones, assignees, mentions, references, closing keywords | M12 | M22 | M28 |
| 13 | Pull requests: create, diff, conflict check, all merge styles | M13 | M23 | M28 |
| 14 | Reviews: inline comments, approvals, review requests, drafts | M14 | M23 | M28 |
| 15 | Forks and pull requests across forks | M15 | M23 | M28 |
| 16 | Webhooks (Gitea's payloads) and commit statuses | M16 | M24 | M28 |
| 17 | Branch and tag protection: required pull requests, approvals, checks | M17 | M24 | M28 |
| 18 | OAuth 2.1 for remote MCP clients; OAuth2 and OpenID Connect provider | M18 | M19 | – |
| 19 | Web UI for everything above; admin panel | – | M19–M25 | – |

## Tier 3 – what makes it complete for daily work

| # | Feature | Milestone |
|---:|---|---|
| 20 | Notifications: watching, inbox, e-mails; password reset and address verification | M26 |
| 21 | REST API compatible with Gitea; CI servers (Woodpecker end to end) | M27, M28 |
| 22 | Releases with assets, attachments, archive downloads | M29 |
| 23 | Web editor and uploads | M30 |
| 24 | Two-factor authentication, passkeys, sessions, rate limiting, audit log | M31 |
| 25 | Global search, indexed code search, command palette | M32 |
| 26 | Issue extras: templates and forms, reactions, pins, locks, due dates, dependencies, time tracking | M33 |
| 27 | Wiki | M34 |
| 28 | Activity feeds, heatmap, insights, following, topics, feeds, template repositories | M35 |

## Tier 4 – moving in and connecting

| # | Feature | Milestone |
|---:|---|---|
| 29 | Import by URL, pull and push mirrors, adoption of existing repositories | M36 |
| 30 | Migration with issues and pull requests from Gitea, GitHub, GitLab; import of a whole Gitea instance | M37 |
| 31 | Git LFS | M38 |
| 32 | External sign-in: OpenID Connect, OAuth2, LDAP, reverse proxy, SMTP | M39 |
| 33 | Signed commits: verification and instance signing | M40 |
| 34 | Projects (boards) | M41 |
| 35 | Pull request extras: auto-merge, CODEOWNERS, suggestions, revert, AGit, conflict resolution | M42 |

## Tier 5 – large subsystems and the long tail

| # | Feature | Milestone |
|---:|---|---|
| 36 | Actions with unmodified act_runner | M43, M44 |
| 37 | Packages: container and generic first, then the language registries | M45, M46 |
| 38 | PostgreSQL, S3-compatible storage, large instances | M47 |
| 39 | Remaining API surface, chat webhook formats, custom hooks, external OpenSSH, incoming mail | M48 |
| 40 | Hardening for 1.0: security review, fuzzing, performance gate, accessibility, translations | M49 |

## Deliberately different from Gitea

| Gitea | ferabido-cove | Why |
|---|---|---|
| Starts `git` for every operation | ferabido library in-process | Speed, no installation, cancellation, one address space for caches |
| Web UI first, API second | Services first; MCP, web and REST are adapters | Agents are first-class users; no logic is written twice |
| Repositories stored by owner and name | Stored by id | Renames and transfers never move directories |
| Forks are full copies | Forks share a per-network object pool | Instant forks, little disk |
| Temporary clones for merges and the web editor | In-memory tree merge and tree editor | No work tree, no disk churn |
| Hook scripts call back into the server | Hooks are Rust callbacks in the process | No process per push, rules in one place |
| `app.ini` with several hundred keys | Defaults, a small `config.toml`, runtime settings | Setup in a minute |
| Four databases | SQLite, later PostgreSQL | Zero setup first; one option for scale |
| Node.js build for the frontend | No frontend build step | `cargo build` is the whole build |
