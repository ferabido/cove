# 06 – REST API and compatibility

ferabido-cove is not a drop-in replacement for Gitea ([ADR 0001](../adr/0001-scope-and-compatibility.md)).
It keeps compatibility where existing software depends on it.

| Surface | Compatible with | Since |
|---|---|---|
| git over HTTP and SSH (protocol v0, v1, v2, shallow, partial, SHA-256) | git | M03, M08 |
| MCP | the pinned MCP revision | M04 |
| OAuth2 endpoints, OpenID Connect discovery | Gitea's paths, so CI servers work | M18 |
| Webhook payloads and headers | Gitea | M16 |
| REST API `/api/v1` | Gitea, for every operation implemented | M27 |
| Runner protocol | act_runner | M43 |
| Package registries | each format's own client | M45 |
| LFS | git-lfs | M38 |
| URL shapes of pages | Gitea, verified with a link corpus | M37 |
| Data | import of a Gitea database and data directory | M37 |

Not compatible on purpose: database schema, `app.ini`, templates and themes, the internal API, hook
scripts in repositories.

## REST API

The REST API is the third interface. It exists for the ecosystem (tea, SDKs, Renovate, CI servers, editor
plugins, the Terraform provider), not as the way the forge's own interfaces talk to it.

- `cove-api` is a thin adapter over the services, like `cove-mcp` and `cove-web`.
- Gitea's OpenAPI document (MIT) is vendored at a pinned version. A contract check validates the responses
  of every implemented operation against Gitea's schemas and reports each operation as implemented, missing
  or deliberately not applicable. The report is the progress counter.
- Token scopes use Gitea's names from M02 on, so one token works for MCP, git and REST.
- Order of implementation: what the tools above need first (M27, M28), then by feature, then the rest (M48).

## CI and integrations

Phase 1 already lets a CI system work without REST: webhooks deliver events (M16), commit statuses are
written through MCP (M16) and through REST later (M28). The end-to-end test with an unmodified Woodpecker
server is the acceptance test of M28. Actions with act_runner follow in M43.

## Migration

| Path | Milestone |
|---|---|
| Import a repository by URL; pull and push mirrors; adopt bare repositories from disk | M36 |
| Migrate a repository with issues, pull requests and releases from Gitea, Forgejo, Gogs, GitHub, GitLab | M37 |
| Import a whole Gitea instance offline (users with password hashes, organizations, repositories, issues, pull requests, keys, hooks) | M37 |
| Old Gitea URLs keep working after an import | M37 |
