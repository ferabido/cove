# Stars (E13.6)

Service `cove_core::stars`, store `cove_store::stars` (migration `0052_stars.sql`), MCP toolset `stars`
(`star_repository`, `unstar_repository`, `list_stargazers`, `list_starred_repositories`), web pages in
[web.md](web.md#stars-e136).

## Rules

| Function | Who may |
|---|---|
| `star_repository`, `unstar_repository` | a signed-in user who may read the repository. A token needs `write:user` (the stars are part of the account) and `read:repository` or more to read the repository; read-only tokens, `System`, deploy keys and anonymous actors cannot. Both are idempotent: a repeat changes nothing and publishes no event |
| `get_star_state`, `is_starred` | whoever may read the repository: the count, and whether the actor starred it |
| `list_stargazers` | whoever may read the repository, so a private repository's stars are as invisible as the repository |
| `list_starred_repositories` | whoever may list repositories: the user's stars **filtered by what the viewer may read** (the same SQL filter and check as the repository lists). Stars on private repositories are hidden from others, and a user who loses access to a repository no longer sees it in their own list. The star stays and shows again when the access returns |

Events: `repository.starred` and `repository.unstarred`, published only when a star was added or removed.

## The counter

`repositories.star_count` (output field `Repository::star_count`, MCP `stars`) is changed in the same transaction as the
`repository_stars` row and only when the row changed, so concurrent stars are counted exactly (the writer is
serialized). No trigger: the schema stays in the portable subset. Deleting a repository drops its star rows by cascade;
`cove_store::account::delete_user` takes the user's stars off the counters before the rows go with the account.
Repository searches sort by it (`discovery::Sort::Stars`, most stars first, index `repositories_star_count`); users and
organizations refuse that sort.

## Lists

Newest star first, keyset on `(starred_at, id)` (user id for stargazers, repository id for starred repositories);
indexes `repository_stars_repository` and `repository_stars_user`. A starred-list page is one query for the page plus
the checks on the rows it read.
