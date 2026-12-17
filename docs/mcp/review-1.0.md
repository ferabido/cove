# MCP surface review for 1.0 (E03.20)

Every tool name, schema and description was checked against [design.md](design.md) by the test
`every_tool_is_named_and_described_consistently` (`crates/cove-mcp/tests/surface_review.rs`), which stays
in the suite so the rules hold after 1.0, and by reading the generated reference ([tools.md](tools.md)).

## Rules the test enforces

- The first word of a name is one of the listed verbs (`get`, `list`, `create`, `update`, `delete`, `set`,
  `add`, `remove`, ...); a new verb is a decision made in the test.
- Titles are short phrases without a full stop; descriptions do not say "this tool", "please" and similar.
- Argument names are `snake_case`; synonyms of the standard names are refused (`repo`, `username`, `page`,
  `per_page`, `offset`, `ref`, ...: use `repository`, `user`, `cursor`, `limit`, `rev`).
- A `list_*` tool takes `cursor` and `limit` together and returns `next_cursor`.
- A result string whose property is named like free text (`body`, `content`, `text`, `summary`, `error`,
  `title`, `description`, ...) is an `Untrusted` value, delimited as data, unless the server writes it itself
  (a short reviewed list). This is the check behind "user content is data" for prompt injection.
- A destructive tool takes `confirm`, except the tools in a short reviewed list (configuration that can be
  added again, stopping a job, unlocking a lock).

## Findings and changes

| Finding | Change |
|---|---|
| `edit_comment` was the only `edit_*` tool; every other change is `update_*` | renamed to `update_comment` |
| `delete_release`, `delete_release_asset`, `delete_package` and `delete_lfs_object` destroy content without the confirmation every other delete tool asks for | take `confirm` (the id, `name` or `name@version`, the oid) |
| `unlink_linked_account` is destructive for the sign-in methods without a confirmation | takes `confirm` (the id) |
| `get_hook_delivery` and `list_hook_deliveries` returned the failure text of a delivery as plain text; it can carry text of the receiving server | `error` is an `Untrusted` value, absent after a success |
| `get_combined_status` accepted `cursor` and `limit` and ignored them (it shared the input type of `list_commit_statuses`) | own input type without them |

## Reviewed and kept

- `whoami` and `search` have no verb in the list: `whoami` is the name every client knows; `search` is the
  one cross-repository search entry point (the others are `search_<thing>`).
- `write_wiki_page` creates or replaces (an upsert with `create_only`), which `create_*`/`update_*` would
  need two tools for.
- `remove_*` is for taking a thing out of a relation (a member from a team, a card from a column);
  `delete_*` destroys the thing itself.
- Tools that take `cursor` without `limit` (`get_diff`, `get_job_log`, `search_code`, `find_files`,
  `compare_refs`, `get_pull_request_diff`, `get_recent_log_entries`) page by lines or by a budget, with
  their own bounds (`max_lines`, `tail`, `max_matches`); the rule above is for `list_*` tools only.
- Several `list_*` tools return a complete small set without paging (sessions, scheduled tasks, topics,
  workflows, signing keys, ...); their size is bounded by the data model, not by user content.
- Exceptions without `confirm`: `detach_pull_mirror` and `delete_push_mirror` (settings, added again with
  one call), `cancel_migration`, `unlock_lfs_file`.

## Cost

The default tool list and typical results are measured in [cost.md](cost.md). The default list stays under
its budget; the reference tool list of an administrator with every toolset is far larger, which is why the
default is small and clients enable toolsets on demand (`enable_toolset`).
