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

## Indexed code search across repositories (E16.2)

Opt-in per instance: the instance setting `code_search_enabled` (MCP `update_instance_settings`, the
administration page). Switching it on queues the job `code_index.sync`, which queues `code_index.update` for
every repository; switching it off removes the index. The same sync runs once a day (a schedule in
`ferabido_cove::jobs`) so a missed push is made up for.

| Part | Where |
|---|---|
| tables, FTS5 trigram index (migration 0117) | `cove-store` `code_index.rs` |
| walk of the tree, text files only | `cove-git` `RepoStorage::index_files` (no child process; library walk) |
| update job, search, limits | `cove-core` `search/index.rs` |
| trigger | the subscriber of the language statistics (`languages::LanguageTracker`) also queues `code_index.update` after pushes to the default branch and repository updates, while the setting is on |

Limits (constants in `search/index.rs`): 256 KiB per file, 20,000 files and 64 MiB of text per repository,
200,000 tree entries; binary and non-UTF-8 files, vendored and generated files (by name, overridden by
`linguist-vendored`/`linguist-generated`) are left out. A file whose blob did not change is not read again.
Forks are indexed like any repository.

Permissions: the visibility filter of the repository lists is part of the one search query, so hits of a
repository the actor may not read never leave the database; making a repository private hides it at once.
Search text: 3 to 200 characters, one line, any case, as a substring; filters `repo`, `owner`, `language`,
`path`. The MCP tool `search_code` without `repository` and the query kind `code` of the global search use it.
Tests: `crates/cove-core/src/tests/code_index.rs`, `crates/cove-mcp/tests/code_index_tools.rs` (end to end
through the job runner).

## Web code search (E16.3)

- The tab `Code` of `/search` (only when `code_search_enabled`; `kind=code` otherwise falls back to the
  overview) lists the files of the index with the matching lines, the matches marked. The overview shows a
  code section too. Links go to `/{owner}/{repo}/src/branch/{branch}/{path}#L{n}`.
- `/{owner}/{repo}/search` (a link in every repository header) searches one repository live through
  `code::search_code` (text or regular expression, case, whole word, directory, file glob). It has a time
  budget and size caps in the service; a search that stops early says why and the button "Continue the
  search" resumes it with the cursor, so a big repository is read in pieces. Works without the index.
- Hits are data (`Part`s, marked or not) and escaped by the template; no HTML is built in Rust.
  Code: `crates/cove-web/src/pages/search_code.rs`, templates `pages/search/repository.html` and
  `partials/code_hits.html`; tests `crates/cove-web/tests/search.rs`.
