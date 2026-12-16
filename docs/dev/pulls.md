# Pull requests (E11.1 to E11.3, E11.6)

Code: `cove_core::pulls` (`crates/cove-core/src/pulls/`), the table part in `cove_store::pulls`, the git side in
`cove_git::pulls` (`RepoStorage::{sync_pull, check_merge, set_pull_head, is_ancestor_of, pull_contains}`).
Migrations 0066 (`pull_requests`, the unit switch, `issue_timeline.commit_count`) and 0068 (`pull_mergeability`).
Later work builds on these services: merge styles (E11.4), close/reopen/auto-close (E11.5), the MCP toolset
(E11.7), reviews (M14).

## The model (E11.1)

A pull request **is an issue** (`issues.kind = 'pull_request'`). It shares with issues the numbers of its
repository, title and body (history of edits), comments, labels, milestone, assignees, reactions, time
tracking, projects, notifications, the timeline and the issue filters; every function of `cove_core::issues`
(`update_issue`, `create_comment`, `list_timeline`, `close_issue`, ...) works on it, with the **pull requests
unit** deciding access (`Unit::PullRequests`; `scope_category` `repository`). `pull_requests` adds one row per
pull request:

| Column | Meaning |
|---|---|
| `head_branch`, `base_branch` | short names, same repository (cross-repository is M15) |
| `head_commit`, `base_commit` | the tips as tracked; `head_commit` stays at the last known tip while the head branch is gone |
| `merge_base` | of the tracked tips; `NULL`: unrelated histories |
| `head_deleted` | the head branch does not exist |
| `is_draft` | draft flag |
| `merged_at`, `merged_by_id`, `merge_commit` | set by the merge services (E11.4); `NULL` until then |

[`PullState`] is derived: `open` (issue open), `merged` (issue closed and `merged_at` set), `closed`.
`PullRequest` (the output of `get_pull_request`) is the `Issue` (flattened) plus these fields and the
mergeability. `PullRequest::pull_ref()` is `refs/pull/<n>/head`.

**The switch.** `repositories.pull_requests_enabled` (default on); `pull_requests_enabled` and
`set_pull_requests_enabled` mirror the issues unit: off, every pull request service answers `NotFound` for
everyone (`repos/access.rs`, `Subject::unit_enabled`), lists and notifications leave the pull requests out, pushes
stop tracking and printing hints. Admins switch it (`RepositoryUpdated` with `pull_requests_enabled`).

**Tracking.** `git_receive::ReceiveHooks::record` runs after every change of references (HTTP and SSH pushes
and the writing services, so also later merges) and calls `pulls::track_push` with the references that
changed. For each *open* pull request of the repository whose head or base branch changed (one indexed
query, at most 200 per push; `track.rs`):

1. one library call (`sync_pull`) moves `refs/pull/<n>/head` to the head branch's tip (any old value, a
   reference transaction) and reports the new tips, the merge base, whether the head is reachable from the base,
   whether the move was a force push (the tracked head is not an ancestor of the new head, or its objects are
   gone) and how many commits it added;
2. one transaction stores the tips, writes the timeline entry, publishes the event and queues the
   mergeability job for the new pair.

The timeline (`issues::list_timeline`, new `TimelineEvent` variants; `issue_timeline.commit_count` holds the count):
`PullPushed { from, to, commits }`, `PullForcePushed { from, to }`, `PullHeadDeleted { branch }`,
`PullHeadRestored { branch }`. Event: `Event::PullRequestHeadMoved { old_head, new_head, force_pushed,
new_commits }`.

Deleting the head branch keeps the pull request, its last head and `refs/pull/<n>/head`
(`head_deleted`, mergeability `unavailable`). Making the branch again resumes tracking (`PullHeadRestored`,
and a force push entry when the new head does not descend from the old one). Closed and merged pull
requests are not tracked; `sync_pull_request(ctx, actor, issue)` looks again (write access to the unit), for
the services that reopen one and to repair a pull request whose tracking failed (it also creates a missing
reference).

Opening ([`create_pull_request`]) sets the reference after the transaction (no git work inside it) and looks
at the branches once more, so a push between the look and the commit is not lost.

## Create and update (E11.2)

`create_pull_request(ctx, actor, CreatePullRequest { repo, head, base, title, body, draft })`: head and base are
short branch names of the repository (`base` defaults to the default branch). Every signed-in actor who may read
the pull requests unit may open one (Gitea's rule; `System` is nobody: `Forbidden`). Checks, in the errors:
`Invalid head|base` (`invalid`, `unknown`, `same_branch`, `no_merge_base`), `Conflict no_changes` (the head has no
commit the base lacks), `Conflict pull_request_exists` (an open one has the same pair). The row is written in one
transaction with the issue, the mergeability job is queued, `Event::IssueOpened` is published; then
`refs/pull/<n>/head` is set and the branches are looked at once more.

`suggest_pull_request(ctx, actor, SuggestPullRequest { repo, head, base }) -> PullSuggestion` returns what creating
would start with: with **one** commit its subject is the title and the rest of its message the body; with
**several** the head branch name (`-`/`_` to spaces, first letter capitalized) is the title and the body lists
`- subject` lines, oldest first (50 commits looked at, `more_commits`); plus the tips, the merge base and the
number of an existing open pull request. Given `title`/`body` win (an empty body is a body).

`update_pull_request(ctx, actor, UpdatePullRequest { pull, title, body, draft, base })`: title and body go through
`issues::update_issue` (history of edits, `TitleChanged`); the draft flag (`PullConvertedToDraft` /
`PullReadyForReview`) and the base branch (`PullBaseChanged`, re-tracked with the merge base of the tracked head
and the new base tip, mergeability job queued) are the pull request's and need it to be open
(`Conflict not_open`). Who: its author and writers of the unit. Everything is validated before anything is
written; the title/body edit is a separate transaction that runs first. `Event::IssueEdited` lists `draft` and
`base` when they changed.

**The hint.** After a push `ReceiveHooks::post_receive` prints, next to `repository: <url>`, for at most 5 of the
branches the push created or moved:

```text
remote: Create a pull request for 'feature':
remote:   <base_url>/<owner>/<repo>/compare/<default>...<branch>
```

(`pulls/hint.rs`; Gitea's compare route, branch names percent-encoded, the page is E11.22). Not for the default
branch, a branch reachable from it, a branch that is the head of an open pull request, an archived repository or
when the unit is off. It is for both HTTP and SSH pushes.

## Mergeability (E11.3)

The job `pulls.mergeability` (`cove_core::pulls::mergeability::JOB`, handler `run_job`, registered in
`rgit_cove::jobs::registry`) computes whether the head merges into the base. Payload: repository and the two tips.
It is queued (unique per pair while pending or running, 3 attempts) when a pull request is opened, when tracking
sees its head or base move (or its head branch come back), and when its base is changed.

`RepoStorage::check_merge(repo, base, head)`: a head reachable from the base is `already_merged`; unrelated
histories (no merge base) are `unrelated`; otherwise the library's `merge_trees` merges the trees in memory
(merge base as base, base tip as ours, head tip as theirs) and the conflicting paths are listed (sorted, at most
1,000, plus the real number). A criss-cross history uses the merge base the library picks (`merge_base`), not a
virtual one. **No work tree, no index and no temporary clone**; the merged blobs and trees the library writes
go into the object store of the repository (as for any merge) and no reference moves (the test compares the
directory layout before and after).

The result is stored by `(repository, base tip, head tip)` in `pull_mergeability` (migration 0068), so a pair
is computed once for any number of pull requests and looks. `PullRequest::mergeability`:

| State | Meaning |
|---|---|
| `checking` | no result for the current pair yet (the job is queued or running) |
| `mergeable` | merges without conflicts |
| `conflict { files, total }` | conflicts in these files |
| `already_merged` | the head is reachable from the base |
| `unrelated` | no common history |
| `unavailable` | the head branch does not exist |
| `closed` | the pull request is merged or closed: nothing is computed |

Results older than 7 days that no open pull request uses any more are deleted after each job. A job whose
tips are gone from the repository (rewritten and collected) ends quietly; time-outs retry. E11.4 (merge
styles) re-checks right before merging and must not trust the cache alone; M17 adds its blockers (reviews,
status checks) next to this state.

## Queries (E11.6)

`list_pull_requests(ctx, actor, ListPullRequests { filters: IssueQuery, state, draft, head, base }, page)` is
`list_issues` for pull requests (same filters, sort, cursors, visibility) plus `PullStateFilter`
(`open` default, `merged`, `closed` = closed unmerged, `finished`, `all`), draft, head and base branch. It costs
the queries of `list_issues` plus one for the pull request columns of the page. `count_pull_requests` gives
open/closed (merged count as closed). **Review state (M14)**: a further field of `ListPullRequests` and a
condition in `cove_store::pulls::push_pull_filter` (EXISTS over the reviews table).

`list_pull_commits` pages the commits (head tip minus merge base, newest first, `code::list_commits_for`);
`get_pull_diff(PullDiffRequest { pull, scope, view })` answers with `code::Diff` for `DiffScope::Whole`
(three-dot base tip...head tip), `Commit { commit }` (against its first parent) or `Range { from, to }`
(tree of `from`, or the merge base, against the tree of `to`). Commits must belong to the pull request
(`Invalid commit|from|to not_in_pull`), `from` must reach `to` (`Invalid range order`). Both need read access to
the code unit too. The timeline (pushes, force pushes: old head not an ancestor of the new one, head deleted
and restored, base changes, draft changes) is `issues::list_timeline`.

## Tests

`cargo test -p cove-core --lib tests::pulls`; with the real git client (the hint in the output of `git push`,
a push and a force push of a head): `cargo test -p cove-test --test pulls_push`.
