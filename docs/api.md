# REST API

`/api/v1` is compatible with Gitea 1.24.5: the same paths, parameters, JSON shapes, status codes and
pagination, so `tea`, the Gitea SDKs, Renovate, Woodpecker and Drone work unchanged.

- **Reference.** The OpenAPI description of the running instance is `/swagger.v1.json` (also
  `/api/v1/swagger.json`); a viewer without scripts is at `/api/swagger`. It is generated from the
  operations the server actually has, so it is always right for this version.
- **Authentication.** `Authorization: token <t>` or `Bearer <t>`, `?access_token=<t>`, HTTP Basic with the
  password or a token as the password, or the web session cookie (with the CSRF header on unsafe methods).
  Tokens have scopes; a call outside a token's scopes is `403`.
- **Errors.** `{"message": "...", "url": "<base>/api/swagger"}` with 401, 403, 404, 409, 422 (per field),
  423 (archived repository), 429 (with `Retry-After`).
- **Pagination.** `page` from 1 and `limit` (default 30, at most 50); `Link` and `X-Total-Count` headers.
- **Differences from Gitea.** A few are deliberate (for example repositories are created private unless
  `private` is false); they are listed with reasons in [dev/api.md](dev/api.md) and enforced by the contract
  test.
- **MCP is the richer interface.** Everything the API does, and more, is a tool: [mcp/tools.md](mcp/tools.md).
