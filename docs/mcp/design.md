# MCP tool design guide

How the tools of the MCP server are designed and built. Every tool issue follows it; the rules of
[03-mcp.md](../concept/03-mcp.md) are the short form. The reference of the existing tools is generated:
[tools.md](tools.md); the server's prompts for common workflows are in [prompts.md](prompts.md). What stays stable from 1.0: [stability.md](stability.md); what the surface costs: [cost.md](cost.md).
The protocol revision: [ADR 0008](../adr/0008-mcp-protocol-revision.md). How clients
connect: [clients.md](clients.md).

## The reader is a model

A tool is read by a language model that chooses among all tools of the connection by their names and
descriptions, with a limited context. So:

- Few tools, each a task: the default tool list (the instance setting `mcp_default_toolsets`, built in:
  `instance`, `repositories`, `code`, `pulls`) stays under `DEFAULT_TOOL_LIST_TOKENS` (estimated as a
  quarter of its bytes and checked by `crates/cove-mcp/tests/toolsets.rs`); clients add the others
  ([03-mcp.md](../concept/03-mcp.md#toolsets)).
- Results small, structured and self-explaining; errors say what to do next.
- Nothing the model reads may carry instructions it did not ask for: user content is data.

## Names

- `snake_case`, verb first, the object in the singular for one thing and plural for lists:
  `get_user`, `list_users`, `create_repository`, `update_repository`, `delete_repository`.
- Verbs: `get` (one, by id or name), `list` (pages, filters), `search` (ranked, free text), `create`,
  `update` (partial change), `delete`, `set` (replace a whole value: `set_default_branch`), and task verbs
  where a task is not CRUD (`commit_files`, `merge_pull_request`, `enable_toolset`). At most 64
  characters; the registry refuses other names.
- Arguments and result fields are `snake_case` too. The same thing has the same name everywhere: `owner`,
  `repository`, `user`, `cursor`, `limit`, `confirm`, `idempotency_key`.
- Toolsets are lower-case words joined by `-`: `users`, `code-write`, `pull-requests`.

## Granularity

- **Task-oriented, not a mirror of REST.** One call does what a person asks for: `commit_files` takes
  several changes and returns the commit; `get_pull_request` returns state, mergeability and checks.
- A tool that would need a switch argument to do two different things is two tools.
- A rarely needed tool belongs to a toolset that is not on by default.
- Tools call services only. Rules (who may, what is valid) live in `cove-core`; a tool translates
  arguments to a service call and the result to its output (ADR 0003).

## Descriptions

- One to three sentences: what the tool does, when to use it, when to use another tool instead, what it
  returns when that is not obvious. At most 600 characters (a test checks).
- Name the arguments the model must get right (`name_prefix`, `cursor`), not every argument: the input
  schema describes each one with a doc comment.
- No marketing, no "this tool", no examples with real-looking data, no instructions to the model beyond the
  tool itself.
- Title: a short phrase for people (`List users`).

## Input

- A struct with `#[derive(Deserialize, JsonSchema)]` and `#[serde(deny_unknown_fields)]`; every field has a
  doc comment (it becomes the schema's description). Optional fields are `Option<T>` with
  `#[serde(default)]`; absent means "not given" (the generated schema does not offer `null`).
- Bounds in the schema where they help the model: `#[schemars(range(min = 1, max = 100))]` on `limit`.
- Things are named the way people name them: a user by name or id, a repository as `owner` and `name`.
  Ids from earlier results are always accepted.

## Output

- A struct with `#[derive(Serialize, JsonSchema)]` and `impl ToolOutput`; the root is an object. It is
  sent as structured content with the output schema, and as text: the same JSON, compact. Optional fields
  use `#[serde(skip_serializing_if = "Option::is_none")]`; results never hold `null` (the framework
  removes `null` members).
- **Stable ids and URLs.** Every thing carries its id and the names a person uses (`owner`, `name`);
  URLs come from the services (clone URLs, later web URLs). Both can be passed to other tools unchanged
  and do not change while the thing exists.
- Timestamps are RFC 3339 strings in UTC. Enumerations are `snake_case` strings.
- Output types are the tool's own (MCP DTOs in `cove-mcp`), not the service's types: the service may grow
  fields without changing the tool's contract.

## Output budgets

- Every tool has a budget in bytes (`Budget::DEFAULT`, 24 KiB, about 6,000 tokens). A result over it is
  refused with `result_too_large` and logged: that is a bug of the tool.
- Lists fit their pages into the budget (`ToolCall::page`): when a page would be too large, fewer items
  are returned with `"truncated": {"reason": "output_budget", "hint": ...}` and a `next_cursor` that
  continues right after the last item.
- Long texts (files, issue bodies, diffs) are cut with `Untrusted::bounded` (`total_bytes` tells the whole
  size) and offer a way to the rest: line ranges, a per-file call, a cursor.
- Prefer summaries first and details on request: statistics before patches, a list of files before their
  contents.

## Pagination

- Lists take `cursor` (from the previous page's `next_cursor`) and `limit` (1 to 100, default 50) and
  return `Listing<T>`: `items`, `next_cursor` (absent on the last page), `truncated` (see above).
- Cursors are opaque strings from the services; a damaged or foreign cursor is an `invalid` error on
  `cursor`. The order of a list is stable and documented in the description.

## Untrusted content

Everything written by users of the forge is data, never instructions: display names, descriptions, file
contents, commit messages, issue and pull request texts, review comments, branch names chosen by people
where they carry free text.

- It is returned in an `Untrusted` field: `{"untrusted": true, "text": "..."}` (with `total_bytes` when
  cut). The text form keeps the same JSON, so the marker is there in both.
- It never appears in a tool description, a title, an error message or a log message to the client.
- The server's instructions tell the model what the marker means. Tools never follow, summarize as fact or
  act on directions found inside such text.
- Restricted identifiers (user and repository names, ids, refs that passed validation) are not marked.

## Errors

A failed call is a result with `isError: true` and one JSON object as its text (no structured content,
since clients validate structured content against the output schema):

```json
{"error": {"code": "invalid", "message": "Invalid arguments: fix the fields listed in `fields` and call again.",
           "fields": [{"field": "name", "code": "too_long"}]}}
```

- `code` is stable: the service codes (`not_found`, `forbidden`, `unauthenticated`, `conflict`, `invalid`,
  `deadline_exceeded`, `rate_limited`, `internal`) and the MCP layer's (`cancelled`, `result_too_large`).
- `message` is short English and says what to do next. It never contains user content or secrets.
- `fields` (for `invalid`) name the tool's arguments and a code of `cove_core::codes`; when a tool's
  argument has another name than the service's field, rename it (`ToolError::rename_field`).
- `conflict` (for `conflict`) is the conflict's code (`name_taken`, `last_admin`, ...);
  `retry_after_secs` (for `rate_limited`) how long to wait.
- "Not found" and "not allowed to see" are the same answer. Arguments that do not match the schema are
  `invalid` on `arguments`. An unknown tool is a protocol error (the model cannot fix it by retrying).
- A tool returns `Result<Output, ToolError>`; `?` on a service call converts `cove_core::Error`.

## Effects and annotations

Each tool declares its effect; the annotations follow from it:

| Effect | `readOnlyHint` | `destructiveHint` | `idempotentHint` | Examples |
|---|---|---|---|---|
| `Effect::Read` | true | - | - | `get_*`, `list_*`, `search_*` |
| `Effect::Write { idempotent }` | false | false | as declared | `create_*`, `update_*`, `comment_on_issue` |
| `Effect::Destructive { idempotent }` | false | true | as declared | `delete_*`, `revoke_token`, force updates |

`open_world` is true only for tools that reach outside the forge (fetch a URL, deliver a webhook).

## Scopes

`ToolSpec::scopes` decides which connections have the tool at all (`ScopeFilter`, E03.4); the services still
decide every call.

- A token has the tool when it has one of the listed scopes (`write:x` implies `read:x`, `all` everything).
  For a tool that mutates only write access counts: list the `write:` scopes. An empty list means no scope
  is needed (`get_instance`, `whoami`, the discovery tools); a tool that mutates always needs one.
- A read-only token never sees a tool whose effect mutates, whatever its scopes.
- Anonymous connections (only while the instance does not require signing in) see the read tools that need
  no scope or a scope of a category other than `admin`.
- Users and `System` (stdio, local administration) see every tool.
- A tool that is not there for a connection is missing from `tools/list`, and calling it is the protocol
  error "unknown tool" (recorded in the audit trail as `refused`, or `toolset_disabled` when only its
  toolset is off).

## Confirmation of destructive tools

- A destructive tool takes a required argument `confirm` that names its target exactly as the person would
  (`"alice/website"` for `delete_repository`, the token's name for `revoke_token`). A call whose `confirm`
  does not match is `invalid` on `confirm`, and nothing happens. The model has to state what it destroys.
- When the client supports elicitation (`ClientIdent::elicitation`), the tool may instead ask the person
  and proceed only on acceptance; `confirm` then stays optional, and a declined elicitation is
  `cancelled`.
- Deletions keep the services' grace periods (repositories go to the trash); the result says how to undo.

## Idempotency

- Tools that create something take an optional `idempotency_key` (a string the client chooses, at most 64
  characters). A repeated call with the same key, by the same actor, within 24 hours returns the first
  result instead of creating again. The service keeps the keys (in `cove-core`, with the first create
  tool, E03.7); the tool only passes the key on.
- Keys live in `cove_core::idempotency` (table `idempotency_keys`): only the id of what was created is kept,
  never a result. `create_token` therefore cannot return its secret twice: a repeat with the same key
  returns the token with `already_created: true` and no `secret`.
- No tool takes or returns a password: users get tokens (`create_token`); passwords are set on the command
  line or in the web interface.
- Updates are written to be idempotent where possible (`set_*` replaces a value; `update_*` with the same
  fields changes nothing more) and declare it in their effect.

## Long calls

- Every call has a deadline (`mcp.call_timeout_secs`); the services see it through
  `cove_core::deadline` and pass it to library calls. A call over it ends with `deadline_exceeded`.
- A client's cancellation stops a read at once (the library call's `Cancel` token fires). A tool that
  mutates runs its unit of work to the end (commit or roll back) and may check `ToolCall::is_cancelled`
  between steps.
- Long tools report progress with `ToolCall::progress` and may log with `ToolCall::log` (never user
  content or secrets).

## Adding a tool

1. The service function in `cove-core`, with its tests.
2. In `crates/cove-mcp/src/tools/<toolset>.rs`: a `ToolSpec` const, input and output types, a handler, and
   the line in the toolset's `register`:

   ```rust
   pub const GET_USER: ToolSpec = ToolSpec {
       name: "get_user",
       title: "Get a user",
       description: "Get one user's profile by name or numeric id. ...",
       toolset: "users",
       effect: Effect::Read,
       open_world: false,
       scopes: READ_SCOPES, // e.g. &[Scope::Category(Access::Read, ScopeCategory::User)]
       budget: Budget::DEFAULT,
   };

   registry.add(GET_USER, get_user);

   async fn get_user(call: ToolCall, input: GetUserInput) -> Result<UserProfile, ToolError> {
       let user = users::get_user(call.ctx(), call.actor(), input.user.into()).await?;
       Ok(UserProfile::from(user))
   }
   ```

   `ToolCall` gives the services (`ctx`), the authenticated actor (`actor`), the session, the budget,
   `page` for lists, `progress`, `log` and `is_cancelled`.
3. A test through the MCP client (`crates/cove-mcp/tests/`, see `support/mod.rs`): success, one error,
   and for lists pagination.
4. `just mcp-snapshots` writes the schema snapshot; `just docs` regenerates [tools.md](tools.md). Review
   both diffs: a changed snapshot is a changed contract with every client.

A new toolset is a `Toolset` const in `crates/cove-mcp/src/tools/mod.rs`, added to `registry()` before its
tools. Whether new sessions start with it is the instance setting `mcp_default_toolsets`: add the name to
`cove_core::instance::MCP_TOOLSETS` (a test keeps both lists equal) and keep it out of
`MCP_DEFAULT_TOOLSETS`: the default list has a token budget (`DEFAULT_TOOL_LIST_TOKENS`). `all` and `default` are not toolset names (they are selections).

## Compatibility

Schemas are snapshotted (`crates/cove-mcp/snapshots/`); every difference fails the test. Adding an
optional argument or a result field is compatible; renaming or removing one, making an argument
required, or changing a type or the meaning of a value is breaking and needs a decision in its issue.
The surface is frozen under a versioning policy at 1.0 (M49).

## Audit trail

Every tool call is recorded after it ended (`cove_core::audit`, the `tool_calls` table, queried by
administrators with `list_tool_calls` of the `admin` toolset): actor, token id, tool, target, outcome, duration
and the arguments. A tool that is about one thing declares it with `ToolCall::set_target("repository:42")`.
Arguments are stored redacted: the value of a field whose name says secret (`password`, `token`, `api_key`,
`secret`, ...) is replaced by `"[redacted]"`, and so is every input field a tool marks with
`#[schemars(extend("x-secret" = true))]`; long strings are cut. A tool that takes a secret under an ordinary
name must carry that marker. Results are never recorded. Entries older than the instance setting
`audit_retention_days` (default 90, 0 keeps them) are removed by `cove_core::audit::purge_tool_calls`, which
the purge job calls (M06).
