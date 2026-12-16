# The REST API (`cove-api`)

The REST API is the third interface, after MCP and the web UI. It follows Gitea's `/api/v1` (version
1.24.5), so that `tea`, the Gitea SDKs, Renovate and similar clients work unchanged. Like the other
interfaces it is a thin adapter: it depends on `cove-core` (and `cove-auth-web` for the session cookie),
runs no SQL, calls no rgit function and decides no permission. Every rule, including token scopes, lives
in the services; the API maps their errors to HTTP.

## Layout

| Module | Content |
|---|---|
| `lib.rs` | `router(ctx, ApiConfig)`, `operations()` |
| `registry.rs` | The operation registry: each route is registered with Gitea's method and path template |
| `auth.rs` | Credentials, the `Caller` extractor, the 30 s deadline |
| `error.rs` | `ApiError` and the mapping from service errors |
| `paging.rs` | `PageCx`: page and limit, Link and `X-Total-Count` |
| `model.rs` | Gitea's JSON shapes (`User`, `Repository`, time rules) |
| `openapi.rs` | The generated description and the viewer |
| `routes/` | One module per area (misc, users, keys, tokens, repos, git_data, contents) |
| `gitea/` | The vendored description (MIT, pinned) |

To add an operation: register it in a module of `routes/` with the path template of Gitea's description
(`routes.get("/repos/{owner}/{repo}", handler)`); a unit test fails when the template is not in the
description. Then add its call to `tests/contract.rs`; that test fails when a registered operation is not
exercised.

## Authentication

| Form | Header or parameter |
|---|---|
| Token | `Authorization: token <t>`, `Authorization: Bearer <t>`, `?access_token=<t>`, `?token=<t>` |
| Basic | `Authorization: Basic` with the password, or an access token as the password (any user name) |
| Session | the web UI's cookie; `x-csrf-token` is required on unsafe methods, and `Sec-Fetch-Site: cross-site` is refused |

Credentials are checked through `git_auth::authenticate_for(.., "api", ..)`, the check the Git transport
uses, so throttling, the rules for passwords and the security log are the same (`interface=api`).
Invalid credentials give 401; they are never treated as anonymous. Scopes are enforced by the services
(`403`). `/api` is rate limited by the guard of the binary.

## Conventions

- Errors are `{"message": "...", "url": "<base>/api/swagger"}`. Mapping: not found 404, unauthenticated
  401, forbidden 403, invalid input 422 (`field: code` for each field), conflict 409, archived repository
  423, rate limited 429 with `Retry-After`, deadline 503, anything else 500. Unparsable JSON is 400.
- Times are RFC 3339 to the second; an absent time is `null`; absent text is `""`; lists are arrays.
- Pagination: `page` (from 1) and `limit` (default 30, at most 50, see `/settings/api`). The reply has
  `Link` (`next`, `last`, `first`, `prev`) and `X-Total-Count`. The services page by cursor, so page N walks
  the cursors of the pages before it (at most page 200), and the total is found by looking up to 500 items
  past the page; beyond that `X-Total-Count` and the `last` link are left out.
- The OpenAPI document is generated from the registry: Gitea's operation objects, with the definitions
  and responses they reference. It is served at `/swagger.v1.json` and `/api/v1/swagger.json`; a viewer
  without scripts is at `/api/swagger`.

## Differences from Gitea

Deliberate, and listed in `DIFFERENT` of `tests/contract.rs`:

- `POST /user/repos` without `private` creates a private repository (Gitea: public).
- `POST .../tags` answers 201, as Gitea's code does (its description says 200). The directory form of
  `GET .../contents/{filepath}` is an array, as in Gitea's code (its description says object).
- `GET .../git/trees/{sha}` takes a commit, branch or tag; a bare tree id is not accepted.
- `q` of `/repos/search` and `/users/search` matches the start of the name; the topic, template, archived
  and team filters are not applied.
- The author, committer and dates options of the `contents` writes are ignored; the commit is made by the
  caller. `GET /repos/{owner}/{repo}/git/blobs/{sha}` and media and archive downloads are not implemented
  (no service reads a blob by object id yet).
- `/user/tokens` is not in Gitea's description; the tokens are under `/users/{username}/tokens`
  (basic authentication), as in Gitea.

## The contract check

`cargo test -p cove-api --test contract` calls every registered operation and validates request and
response bodies against the schemas of the vendored description (`cove_test::contract`): types,
`$ref`, `required`, date-time format, and properties the schema does not declare (an invented or
misspelt field fails). A success status must be documented; error bodies must have the Gitea form.
`null` is accepted for any value. The same file keeps the progress counter in `README.md` between
`api-progress` markers: run it with `COVE_DEV_UPDATE_DOCS=1` to refresh the numbers, otherwise it fails
when they are out of date. Operations the project will never implement (ActivityPub) are counted as not
applicable; everything else missing is counted as missing until M48 classifies it.

## Client tests

`tests/clients.rs` replays the calls of `tea` and clones and pushes with git. `scripts/api-smoke.sh` runs
the real `tea` and the Gitea Go SDK (`scripts/api-sdk`), both at pinned versions, against the built
server; the CI job `api clients` runs it.
