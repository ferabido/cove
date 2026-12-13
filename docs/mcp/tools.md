# MCP tool reference

<!-- Generated from the tool registry of crates/cove-mcp. Do not edit: run `just docs`
(or `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-mcp --test reference`). -->

Every tool of the MCP server at `/mcp`, by toolset. How tools are designed: [design.md](design.md).
A tool exists for a connection only when its toolset is enabled and the connection's token has one of
its scopes; the services still decide every call. Results are JSON objects (`structuredContent`, with
the same JSON as text); errors are results with `isError: true` and the text
`{"error": {"code", "message", ...}}`.

| Toolset | Default | Tools | Description |
|---|---|---|---|
| `instance` | yes | (none yet) | The instance and this connection: who you are, what the server offers, which toolsets exist and how to enable them. |
| `users` | yes | `list_users`, `get_user` | User accounts: list and look up users; administrators create, change and disable them. |
| `repositories` | yes | (none yet) | Repositories: list, look up, create, change and delete them. |

## Toolset `users`: Users

User accounts: list and look up users; administrators create, change and disable them.

### `list_users`: List users

List the users of the instance, ordered by name, one page at a time. Filter by the start of the name with name_prefix. Private fields (e-mail, administrator, state) are shown only for yourself and to administrators. Use get_user for one user you know by name.

- Effect: read-only
- Token scopes: `read:user` or `read:admin`
- Output budget: 24 KiB

Arguments:

| Argument | Type | Required | Description |
|---|---|---|---|
| `cursor` | string | no | The next_cursor of the previous page; omit for the first page. |
| `limit` | integer | no | The most users on the page, 1 to 100; 50 when omitted. |
| `name_prefix` | string | no | Only users whose name starts with this text (case does not matter). |

Result:

| Field | Type | Required | Description |
|---|---|---|---|
| `items` | array of UserItem | yes | The items, in the list's order. |
| `next_cursor` | string | no | Pass this as `cursor` to get the next page. Absent on the last page. |
| `truncated` | Truncation | no | Present when the page holds fewer items than asked because of the output budget. |

Schemas: [`snapshots/list_users.json`](../../crates/cove-mcp/snapshots/list_users.json)

### `get_user`: Get a user

Get one user's profile by name or numeric id. Private fields (e-mail, administrator, state) are shown only for yourself and to administrators.

- Effect: read-only
- Token scopes: `read:user` or `read:admin`
- Output budget: 24 KiB

Arguments:

| Argument | Type | Required | Description |
|---|---|---|---|
| `user` | integer or string | yes | The user: the name (case does not matter) or the numeric id. |

Result:

| Field | Type | Required | Description |
|---|---|---|---|
| `created_at` | string | yes | When the account was created (RFC 3339, UTC). |
| `id` | integer | yes | The stable id. |
| `name` | string | yes | The name (letters, digits, `-`, `_`, `.`); case-insensitively unique. |
| `display_name` | Untrusted | no | The display name the user chose (user content); absent when none. |
| `private` | PrivateFields | no | Present only for yourself and to administrators. |

Schemas: [`snapshots/get_user.json`](../../crates/cove-mcp/snapshots/get_user.json)
