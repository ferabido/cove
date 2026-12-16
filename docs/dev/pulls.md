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

## Tests

`cargo test -p cove-core --lib tests::pulls`.
