# Forks (E05.15 to E05.17, E11.14, E11.15)

Code: `cove_core::repos` (`fork.rs`: `fork_repository`, `get_fork_info`, `list_forks`; `fork_sync.rs`: `sync_fork`),
the table part in `cove_store::forks`, the git side in `cove_git::fork` (`RepoStorage::{pool_take_in, create_fork,
remove_pool, import_branch, fast_forward_from}`). Migrations 0079 (`fork_networks`, `repositories.fork_*`) and 0080
(`pull_requests.head_repository_*`). Cross-repository pull requests are described at the end and in `pulls.md`.

## Fork networks and the object pool

A fork network is the set of repositories that descend from one repository. It exists from the first fork on
(`fork_networks`, `repositories.fork_network_id`; the repository that was forked first joins it). Each network
has **one object pool**, a bare repository at `pools/<network id>.git` in the data directory
(`RepoStorage::pools_dir`, next to `repos/` and `trash/`).

- A fork is a clone that **borrows** its objects from the pool through `objects/info/alternates`. Forking never
  copies what the pool has, so a fork costs the directory, the refs and nothing else, and stays that small
  until somebody pushes to it (the test measures the object directory of a fork of a repository with 300 kB of
  content: under 30 kB, with the pool holding the content once).
- **The pool takes the parent in first** (`pool_take_in`): the tips of the parent are fetched into the pool as
  `refs/network/<repository id>/heads|tags`, in-process. That is the one step that costs time and disk in
  proportion to the parent, and it only copies what the pool lacks: the first fork of a repository copies it
  once, every later fork (of any member) copies only what was pushed since.
- **The pool only grows.** Nothing in this crate runs `gc` or `prune` on a pool, so a garbage collection in any
  member can never remove an object another member borrows: members own their own objects, the pool's are
  never touched. A member's `gc` (without `-l`) may copy borrowed objects into the member; it never loses any.
- **Leaving the pool needs no copy**: deleting, privatizing or transferring a parent changes nothing for its
  forks, because they borrow from the pool and not from the parent. The last member of a network that is deleted
  takes the pool with it (after the commit; `delete_repository`). A failed commit leaves the pool alone.
- The slow step runs **outside** the database transaction; the row, the (fast) clone and the commit follow as
  for any repository, and a failed commit moves the new directory to the trash.

### How objects move without a child process

`ferabido` fetches from local paths by starting `git-upload-pack`. The server must not start programs, so the
transfers between repositories of one instance go through the library's `Connector`: a fetch of
`ssh://cove.invalid/repository.git` connects to `ferabido::serve::upload_pack` on a thread of this process,
reading the source repository, through a bounded in-memory pipe (`cove_git::fork`). The URL is never resolved.
The same mechanism creates the fork (`Repository::clone` with `reference(pool)` and the connector) and brings a
pull request's head into the base (`import_branch`: only the objects, no reference).

## Rules (`fork_repository`)

- Whoever may read the code may fork it, into their own account or into an organization whose repositories
  they may create (`repos::access::create`); a token needs `write:repository`.
- The fork has the parent's visibility, description, default branch, object format and language statistics; it
  has its branches and tags, not its issues, pull requests, labels, collaborators or settings.
- Conflicts: `empty_repository`, `fork_exists` (one fork per owner and parent), `own_repository` (the owner of
  the parent), `name_taken`. Events: `repository.created` and `repository.forked`.
- A fork of a private repository is private; a public parent that becomes private leaves its forks as they are.
- `get_fork_info`: `is_fork`, the parent (when it exists and the actor may read it), the number of forks.
  `list_forks`: the direct forks the actor may see, by name, with the same visibility filter as every list.

## Sync (`sync_fork`)

Brings a branch of the fork (default: its default branch) up to date with the same branch of its parent: the
parent's objects arrive in-process, then the branch moves in one reference transaction that expects the old
tip. Result `ForkSync { state }`:

| State | Meaning |
|---|---|
| `up_to_date` | the fork's branch has everything the parent's has |
| `fast_forwarded` | the branch moved (or was created) at the parent's tip; `commits` says how many it gained |
| `diverged` | both have commits the other lacks (`ahead`, `behind`); nothing changed |

Needs write access to the fork's code; branch protection applies; the change is recorded like a push (so pull
requests of the fork are tracked). Conflicts: `not_a_fork`, `parent_gone` (deleted, or not readable by the actor:
nothing of a repository the actor cannot see crosses over), `branch_changed`; `Invalid branch unknown` when the
parent has no such branch.

## Cross-repository pull requests (E11.14, E11.15)

`create_pull_request` takes `head_repo` (a repository of the same network that the actor may read; anything
else is `Invalid head_repo` `unknown` or `head_repository_unrelated`). The pull request is an issue of the
**base** repository (numbers, permissions, reviews, merge: all there). Its head objects are brought into the base
by `import_branch` and **live in the base from then on** under `refs/pull/<n>/head`, which follows the fork:

- every push to the head repository's branch re-tracks the pull request (`track_push` also looks for open pull
  requests whose `head_repository_id` is the pushed repository), with the same timeline entries and events as for
  a pull request inside one repository;
- the merge reads `refs/pull/<n>/head` of the base (it brings it up to date first); the branch of the fork is never
  deleted by a merge, and the merge commit says `from owner/name:branch`;
- the pull request survives the deletion of the fork: `head_repository.deleted` is true, its last head stays,
  nothing is tracked any more, and it can still be viewed and merged;
- a private fork stays private: the pull request, its commits and `refs/pull/<n>/head` belong to the base and are
  readable by whoever reads the base; the fork itself only by those who may read it (the opener must be able to
  read it to name it);
- `update_branch` refuses (`cross_repository`): the head branch is in another repository.

`PullRequest::head_repository` (`id`, `full_name`, `deleted`) and `PullRequest::checkout` (`reference`, `branch`,
`fetch_command`, `switch_command`) are part of the data. `refs/pull/<n>/head` is fetchable with the normal smart
HTTP and SSH transports by those who may read the base repository (`git fetch origin pull/1/head`).

## Known gaps (ferabido)

- No in-process fetch or clone from a local path in `ferabido` (it starts `git-upload-pack`); the `Connector`
  workaround above replaces it.
- No API to write, remove or dissociate `objects/info/alternates` on an existing repository, and no hard-link or
  move of objects into a pool: the first fork of a repository copies its objects into the pool once (the parent
  keeps its own copy), and a repository cannot leave its pool.
- The web has no fork button or fork list yet; the pull request page shows `owner/name:branch` for cross pulls.
