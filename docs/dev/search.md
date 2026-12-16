# Search

Search has three layers, built in the order of ADR 0003: a service in `cove-core`, the MCP tool, then the web
page and the REST routes. No interface decides who may see a hit: every kind is answered by a list that
already applies the access check.

## Global search (E16.1)

`cove_core::search` takes one query text and answers one kind of result at a time (`search`) or the first
hits of every kind (`overview`).

| Kind | Answered by | Shows |
|---|---|---|
| repositories | `discovery::search_repositories` | what the actor may read (SQL twin of the access decision) |
| users, organizations | `discovery::search_users`, `search_organizations` | as in discovery |
| issues, pull requests | `issues::list_issues` across repositories | repositories the actor may read, unit on; text is the FTS5 search over title, body and comments |

The query language (`search::query`): free words plus qualifiers `repo:owner/name`, `owner:`, `is:open`,
`is:closed`, `is:merged`, `is:issue`, `is:pr`, `author:`, `assignee:`, `mentions:`, `label:` (repeatable),
`milestone:`, and for code `language:` and `path:`. A value with spaces is quoted. A word with a colon that is
not a qualifier stays text. A qualifier a kind cannot have makes that kind empty (users have no labels);
the default state of issues is *all*.

Rules that keep the permission filtering in one place:

- `repo:` of a repository the actor may not see is an empty result, the same answer as for a repository that
  does not exist.
- The cursor is the cursor of the list underneath; keep query and kind the same while paging.
- The instance setting `discovery_requires_sign_in` hides the whole search from anonymous actors.

Interfaces: MCP tool `search` (toolset `search`; without `kind` the first hits of every kind, with it one
page), web page `/search` (`crates/cove-web/src/pages/search.rs`, tabs per kind, a search box in the header).
Tests: `crates/cove-core/src/tests/search.rs`, `crates/cove-mcp/tests/search_tools.rs`,
`crates/cove-web/tests/search.rs`.
