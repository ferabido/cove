# Pull requests (E11.1 to E11.13)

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
`ferabido_cove::jobs::registry`) computes whether the head merges into the base. Payload: repository and the two tips.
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
styles) re-checks right before merging and must not trust the cache alone; the blockers of branch protection
(reviews, status checks, merge list; [protection.md](protection.md)) come next to this state in `PullRequest::blockers`.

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

## Merge styles (E11.4)

`pulls::merge_pull_request` merges an open, non-draft pull request into its base. The repository allows a
set of styles and names a default (`repositories.pull_merge_styles`, `pull_default_merge_style`, migration
0071; read with `get_merge_settings`, changed with `set_merge_settings` by a repository admin). The styles:

- `merge`: a merge commit with parents `[base, head]`, author and committer the merger.
- `squash`: one commit on the base; author is the pull request's author (the merger when the account is
  gone), committer the merger; co-authors of the squashed commits become `Co-authored-by:` trailers.
- `rebase`: the commits of `base..head` replayed on the base (ferabido `replay`, same ids as `git rebase` with the
  same identities and dates); committer the merger. Merge commits among them, or more than 1000 commits,
  refuse the style.
- `fast_forward_only`: moves the base to the head; refused unless the base is an ancestor of the head.

Messages follow Gitea's defaults: `Merge pull request '<title>' (#n) from <head> into <base>` and
`<title> (#n)` followed by `* <summary>` lines for a squash. `title`/`message` replace them for merge and
squash and are ignored for rebase and fast-forward. The `Reviewed-on` trailer is left to E11.34.

Atomicity: `cove_git::RepoStorage::merge_branches` writes the new base tip and, with `delete_branch`, the
deletion of the head branch in ONE reference transaction with expected old values. A lost race gives
conflict `branch_changed` (base) or `head_changed` (head) and nothing changes. The mergeability cache is
not trusted: the merge recomputes the trees; conflicts return `MergeOutcome::Conflicts` (sorted files).
The `RefProtection` hook is asked for the base (`Update`) and, with `delete_branch`, for the head
(`Delete`) before anything is written. After the write the service records `set_merged`, a `pull_merged`
timeline entry, the event `pull_request.merged` (notifications: closed) and the push event.

## Close, reopen, retarget, auto-close (E11.5)

- `close_pull_request`: a merged pull request cannot be closed (conflict `merged`); otherwise the issue rules.
- `reopen_pull_request` is refused when the pull request is merged (`merged`), the head branch (`head_deleted`)
  or base branch (`base_missing`) is gone, the head is already in the base (`head_in_base`) or another open
  pull request has the same pair (`pull_request_exists`).
- Closing keywords (`fixes #n`, E10.8 parser) in the title and body, and in the squash commit messages, close
  issues when the base is the default branch. The merger's permissions decide; a refusal is skipped.
- Manual merge: a push that makes the head of an open pull request reachable from its base marks it merged
  (style `manual`, merge commit found by bisecting the first-parent chain of the base, pusher as merger).
- Retarget (decision): when the head branch is deleted by a merge, other open pull requests that used it as
  their base move to the merged pull request's base. Deleting a base branch otherwise leaves the pull
  request open; merging it reports `base_missing`.

## Pull requests across forks (E11.14, E11.15)

`CreatePullRequest::head_repo` names a repository of the same fork network (readable by the actor) that holds
the head branch; `pull_requests.head_repository_id` (set to NULL when that repository is deleted) and
`head_repository_label` (`owner/name`, non-NULL marks a cross-repository pull request; migration 0080) record it.
The head objects live in the base repository under `refs/pull/<n>/head`; the head branch name is not a branch of
the base. A push to the fork re-tracks the pull request; a deleted fork freezes it at its last head; `update_branch`
is `Conflict cross_repository`; a merge never deletes the fork's branch. `PullRequest::head_repository` and
`PullRequest::checkout` (`git fetch origin pull/<n>/head:pr-<n>`, `git switch pr-<n>`) carry the data. Details:
`forks.md`.

## MCP toolset `pulls` (E11.7)

Non-default toolset `pulls` (`crates/cove-mcp/src/tools/pulls.rs`): `list_pull_requests`,
`get_pull_request` (includes mergeability, allowed styles, first timeline page, and `checks`, which is
`{"state":"none","items":[]}` until commit statuses exist in M16), `get_pull_request_diff` (stats first, patch
on request, cursors, like `get_diff`), `list_pull_request_commits`, `create_pull_request`,
`update_pull_request`, `merge_pull_request` (destructive: `confirm` must be `owner/name#number`; conflicts
come back as `status: conflict`), `close_pull_request`, `reopen_pull_request`. Comments and labels use the
`issues` tools. There is no tool for the merge settings.

## Drafts (E11.11)

A pull request is a draft when its `is_draft` flag is set **or** its title starts with a draft prefix
(`Ctx::draft_prefixes`, default `WIP:` and `[WIP]` as in Gitea; case-insensitive, white space before the prefix
is ignored; set with `CtxBuilder::draft_prefixes`). `PullRequest::draft`, `ListedPullRequest::draft` and the
`draft` filter of `list_pull_requests` (`cove_store::pulls::PullFilter::title_prefixes`, a `lower(title) LIKE`)
all use this effective state, and `merge_pull_request` refuses a draft (`Conflict draft`) for either reason.

- Converting to a draft (`update_pull_request` with `draft: true`) sets the flag and leaves the title alone;
  ready for review (`draft: false`) clears the flag **and removes the prefixes from the title**, so the pull
  request really leaves the draft state. Both write `PullConvertedToDraft` / `PullReadyForReview`.
- Editing the title so that the effective state changes (adding or removing a prefix) writes the same
  timeline entry without touching the flag.
- Only open pull requests change their draft state (`Conflict not_open`).

## Update branch (E11.12)

`pulls::update_branch(ctx, actor, UpdateBranch { pull, method, expected_head })` brings the head branch up to
date with the base (code in `pulls/update_branch.rs`, git side `RepoStorage::update_branch`). `UpdateMethod`:

- `merge`: a merge commit on the head with parents `[head, base]` (author and committer the actor, message
  `Merge branch '<base>' into <head>`). When the head is an ancestor of the base the head fast-forwards.
- `rebase`: the commits `base..head` replayed on the base tip (ferabido `replay`; author kept, committer the
  actor); the head branch is rewritten (a force update that the protection hook sees as `Update`). Merge
  commits among them or more than 1000 commits refuse it (`rebase_not_possible`, `too_many_commits`).

Who: write access to the repository of the head branch (the decision a push gets) and read access to the pull
requests unit; the `RefProtection` hook is asked for an `Update` of the head branch before anything is
written. The pull request must be open. `expected_head` pins the head tip the caller looked at
(`Conflict head_changed`); the head branch moves in ONE reference transaction with the tip the work was built on
as expected value. Conflicts are returned by `try_update_branch` as `UpdateOutcome::Conflicts { files, total }` (`update_branch` itself, whose result is `UpdatedBranch { head, method, old_head, base }`, answers `Conflict merge_conflicts`) and change nothing; a
head that already contains the base is `Conflict up_to_date`. Afterwards the change is recorded like a push, so
tracking updates the pull request (a rebase shows as a force push in the timeline).

## Inline comments, reviews and review requests (E11.8 to E11.10)

Code: `pulls/review_comments.rs` (threads), `pulls/reviews.rs` (reviews, summary, dismissal, settings),
`pulls/review_requests.rs`, `pulls/review_anchor.rs` (placement), `pulls/review_timeline.rs` (timeline
entries); store: `cove_store::reviews`. Migrations 0072 (`pull_reviews`, the repository setting
`pull_dismiss_stale_approvals`), 0073 (`pull_review_threads`, `pull_review_comments`), 0074
(`pull_review_requests`), 0075 (`issue_timeline.review_id|thread_id|team_id`).

**Threads (E11.8).** `create_review_comment` opens a thread on a line or range (`start_line..line`) of a file on
the `new` side (head) or `old` side (merge base). The file must be a text file of the diff on that side
(`Invalid path not_in_diff|not_text`), lines must exist (`Invalid line out_of_range`). The thread stores the
commit it was made on (`original`), a code snapshot (two lines before and the commented ones) and its current
place. A comment made on an older commit is mapped to the head at once. `reply_to_thread`, `resolve_thread` /
`reopen_thread` (the thread's author, the pull request's author or a writer), `list_review_threads` (filters
all, unresolved, resolved, outdated; optional path), `get_review_thread`. A reply or a single comment outside
a pending review is published at once (the single comment as an automatic `commented` review) and shows in the
timeline with its code context.

**Placement.** The algorithm is documented in `review_anchor.rs` and runs from `track::sync_one` whenever the
head or the merge base moved: a tree diff per (anchor commit, new commit) without renames and context, lines
mapped through the hunks (a pure insertion shifts what follows, a changed line is gone, a range moves only
when no hunk with old lines touches it). Normal pushes, force pushes and rebases are the same mapping. Threads
whose lines are gone, whose file is gone or renamed, or whose anchor commit is collected are `outdated`: they
keep their last place and snapshot and are not moved again. Each move is guarded by the anchor commit it was
computed from. Not done: following renames.

**Reviews (E11.9).** One pending review per user and pull request, private to its author (also its comments,
threads and the review itself in every listing). `start_review` is idempotent; comments join it
automatically. `submit_review(verdict approve|request_changes|comment, body)`: the author of the pull request
can only comment (`Conflict own_pull_request`), a change request or comment needs a body or an inline comment,
the pull request must be open. Submitting ends the reviewer's open requests, writes a timeline entry with the
threads and code, records mentions and notifies like a comment. `get_review_summary` derives the decision from
the latest approving or change-requesting review of each reviewer that is not dismissed: any change request is
`changes_requested`, else any approval `approved`, else `review_required`; `stale` marks approvals of an older
head. `dismiss_review` (writers; message required; only decisive reviews, once) keeps the verdict readable
and records a timeline entry. The repository setting `dismiss_stale_approvals` (`get_review_settings`,
`set_review_settings`, admins) makes a push that moves the head dismiss the approvals (reason `stale`).
`list_pull_requests` takes `review: approved|changes_requested|review_required` and
`review_requested_from_me`. How approvals count towards merging is M17.

**Requests (E11.10).** `request_reviews` / `remove_review_requests` (author or writer, open pull request):
users must be active, not the author and able to read the pull requests; teams must belong to the
repository's organization and read its pull requests. Asking again after an answered request makes a new one
and notifies again. Notifications reuse the reason `assigned` (the database allows only mentioned, assigned,
subscribed, watching); the kind is `pull_request.review_requested`. Teams notify their members (at most 100,
not the actor or the author). "Requested from me" includes the requests to the user's teams.

## Auto-merge (E11.28)

`pulls/auto_merge.rs`, migration 0135 (`pull_auto_merges`, one row per pull request). `schedule_auto_merge`
stores the wish (style, title, message, `delete_branch`, `keep_on_push`) for an open pull request and then tries
it once: when nothing stands in the way the pull request is merged at once (`AutoMergeOutcome::Merged`),
otherwise it is `Scheduled` and the row remembers the code of the first blocker (`blocker`). The merge is
made with the permissions of the user who scheduled it (their blockers, their merge list).

The attempt is made again **by the services that change what a merge needs**, best effort and inline: a commit
status for the head commit (`create_commit_status`), a review submitted or dismissed, and `track_push` (the head
or base branch of the pull request moved). There is no event subscriber and no job: the tests drive it with the
same service calls a client makes. A push to the head **cancels** the schedule unless `keep_on_push`; a closed
or merged pull request, a deleted head branch, a vanished scheduler or a merge that conflicts remove it; a draft,
a protection blocker or a base that moved (`branch_changed`) keep it. The recursion merge -> track -> merge is cut
by a boxed future (`after_change`). `PullRequest::auto_merge` carries the schedule of an open pull request.

Tools: `enable_auto_merge`, `cancel_auto_merge`, `get_auto_merge` (`tools/pull_extras.rs`). Web: the merge box
shows "merge when ready" while forms are hidden by blockers and the schedule with a cancel button.

## Code owners (E11.29)

`pulls/codeowners.rs`, migration 0136 (`ref_protection_rules.require_code_owner_reviews`). The file is read from
the **base branch** (`CODEOWNERS`, `docs/CODEOWNERS`, `.gitea/CODEOWNERS`; the first that exists). Gitea's
syntax: `pattern owner...`, `#` comments, patterns are regular expressions (the `regex` crate, so no look-around or
back-references; size-limited) that must match the whole path, `!pattern` applies to the files the pattern does
**not** match, owners are `@user` and `@organization/team` (e-mail addresses are ignored). **Precedence:** rules do
not override each other; every rule that applies to a changed file adds its owners (as Gitea does, unlike GitHub's
last-match-wins). A rule that covers at least one changed file is a *group*: one approval by any of its owners
(who may write; a stale approval counts unless the rule dismisses them) satisfies it; a group whose only owner
is the author is `exempt`.

**Provenance.** These semantics were written from memory of Gitea's documented behaviour; Gitea's sources were not
read (no network access in the work session) and no Forgejo code was read. They are the **chosen semantics** of this
forge; verify them against Gitea's MIT-licensed `modules/issue/template`/`models/issues/pull` code before relying on
fine points (whole-path regex anchoring, handling of `!` rules).

`get_code_owners` lists the groups with their files and state. Owners are **asked to review** (`request_reviews`
as the system, owners who reviewed or were asked are skipped, the author never) when a pull request opens, when it
leaves the draft state, when its head or base moves, and on `request_code_owner_reviews`. A branch rule with
`require_code_owner_reviews` adds the blocker `code_owner_review_required` (`MergeBlocker::CodeOwnerReviewRequired`)
while a group waits; evaluating it reads no pull request (the protection check runs inside `get_pull_request`) and
compares the tracked tips of base and head. Tools: `get_code_owners`, `request_code_owner_reviews`; the rule field
is on `create_protection_rule` / `update_protection_rule` and the web form. Not covered: sections of the file,
required reviews per file count, owners by e-mail.

## Suggested changes (E11.30)

`pulls/suggestions.rs`, no migration. A review comment holds a fenced block with the info string `suggestion`
(three or more backticks); the first block of a comment counts, and its lines replace the lines the thread is
about (`start_line` to `line`, new side). An empty block deletes them. `apply_suggestions` takes comment ids,
checks every one (published, a suggestion, thread on the new side, **not outdated and anchored on the current
head**, no overlap between them) and then makes **one commit** on the head branch through `commit_files`, by the
actor, with `expected_tip` and the blob of each file read, so a concurrent push is `head_changed` and nothing is
lost. The head repository is the fork for a cross-repository pull request; the actor needs write access to it
(a maintainer-edit grant, E11.32, opens the branch to maintainers). Line endings are kept; only UTF-8 text files
qualify. An applied suggestion is told from an open one by its thread: the changed lines make it outdated on
the next tracking. Tool `apply_suggestions` (toolset `pulls_advanced`; `list_review_threads` marks comments with
`suggestion`), button "Apply suggestion" under such a comment on the files tab. Tests:
`tests/pulls_suggestions.rs`, `cove-mcp/tests/pulls_extras_tools.rs`, `cove-web/tests/pull_suggestions.rs`.

## Revert and cherry-pick (E11.31)

`pulls/pick.rs` over `cove_git::write::pick_commit` (`write/pick.rs`), no migration. A commit is applied
(`cherry_pick`: `cherry_pick_tree`) or undone (`revert`: the library has no revert, so it is the three-way merge
`merge_trees(base = commit, ours = target tip, theirs = the commit's parent)`) on the tip of a target branch,
entirely in memory, and the result is a **new branch** with one commit on top of the tip. Nothing existing moves,
so there is no expected-tip race; the new ref is created with an expected-absent transaction. A merge commit needs
`mainline` (the parent, from 1, the changes are measured against), any other commit refuses one; a root commit
cannot be picked. A conflict is the outcome `Conflicts` with the files and makes nothing; a change the target
already has (or never had, for a revert) is `nothing_to_commit`. The default branch name is
`cherry-pick-<7 hex>-<target>` / `revert-<7 hex>-<target>`, numbered from 2 when taken; a given name that is
taken is `branch_exists`. A pull request from the new branch to the target is opened unless `open_pull_request`
is false (a failure to open it leaves the branch). `revert_pull_request` reverts a merged pull request's merge
commit (mainline 1 for a merge-style merge, none for squash and rebase results) with the title `Revert "<title>"`
and the body `Reverts #<n>.`. Tools `cherry_pick_commit`, `revert_commit`, `revert_pull_request`; the web has a
Revert button on a merged pull request and a "Cherry-pick or revert" form on the commit page (writers only).

## Conflict resolution (E11.35)

`pulls/conflicts.rs`, git side `cove-git/src/write/resolve.rs`. `get_merge_conflicts` merges the base into the head
in memory (`merge_trees`, ours = head, theirs = base) and lists the conflicted files: the ancestor's, head's and
base's text (a side over 256 KiB or not UTF-8 makes the file `binary`: head or base only) and the merge's attempt
with conflict markers; it reads with read access. `resolve_conflicts` needs a resolution for **every** conflicted file
(`head`, `base` or the complete `content`; a side that deleted the file deletes it) and refuses a resolution for a
file that does not conflict (`unresolved_conflicts`), so nothing is half done. The result is a merge commit (parents
head tip and base tip, as `update_branch` makes) on the head branch in one reference transaction with
`expected_head` as the old value (`head_changed`), checked by the protection hook like any update of that branch and
recorded as a push. Only pull requests inside one repository (`cross_repository` otherwise: the head branch of a fork
is changed by pushing, and the fork may lack the base's objects). Tools `get_merge_conflicts`, `resolve_conflicts`;
the web page `/{owner}/{repo}/pulls/{n}/conflicts` has one text box per file, filled with the merge's attempt, and
radio buttons for the two sides; the merge box links to it for a writer.

## Merge message templates (E11.34)

`pulls/merge_template.rs`. The merger reads `.gitea/default_merge_message/MERGE_TEMPLATE.md` (merge style) or
`SQUASH_TEMPLATE.md` (squash) from the **default branch** (up to 16 KiB; the other names Gitea knows belong to styles that
write no message and are ignored). The first line is the subject, the rest the body; `${Name}` variables are
replaced (`PullRequestTitle`, `PullRequestDescription`, `PullRequestPosterName`, `PullRequestIndex`,
`PullRequestReference`, `BaseRepoOwnerName`, `BaseRepoName`, `BaseBranch`, `HeadRepoOwnerName`, `HeadRepoName`,
`HeadBranch`, `ReviewedOn`, `ReviewedBy`, `CommitTitle`, `Description`, `CoAuthors`; the module documentation has the
table), unknown names stay. A `title` or `message` given to the merge replaces the subject or body; with a template
nothing is appended (no automatic `Co-authored-by:`: use `${CoAuthors}`). Without a template the Gitea default
messages apply as before. The merge preview and the tools did not change; the template is read at merge time
under the merger's rights.

## Maintainer edits and edit-by-fork (E11.32)

`pulls/maintainer.rs` and `pulls/propose.rs`, migration 0138 (`pull_requests.allow_maintainer_edits`, default on).

**Maintainer edits.** For an open pull request from a fork, whoever may write to the **base** repository (checked
as `repository_for_git(base, write)`, so tokens and scopes count) may change the pull request's **head branch**
in the fork while the author allows it, and nothing else of the fork:

- through the commit service (`commit_files`; the web editor, suggestions and conflict resolution use it): an
  update of exactly that branch, no new branch;
- with git: the push is let in at the request start (`git_auth::authorize`) when the user maintains at least one
  such branch, and `pre_receive` refuses everything but a fast-forward of such a branch (`you may only add commits
  to the head branch of a pull request that allows maintainer edits`). The protection rules of the fork apply as
  for anybody.

The grant ends with the pull request (merged, closed, head deleted) and when `set_maintainer_edits` switches it
off; only the author or a writer of the fork may. Pull requests inside one repository have nothing to switch
(`same_repository`). The flag is `PullRequest::allow_maintainer_edits` (pull request views show it for forks).

**Edit-by-fork.** `propose_change` commits file changes (the commit service's `FileOp`s with their expected
blobs) to a new branch `patch-<n>` and opens a pull request. A writer gets the branch in the repository; anyone
else gets their fork (made on the way, one per owner), its base branch brought up to date with `sync_fork`
(`fork_diverged` when the fork has commits of its own there) and the pull request from the fork, maintainer edits
allowed. A stale expected blob is the `Conflicts` outcome and commits nothing. The web editor (M30) offers its
pages to a signed-in user who may not write (when the repository has pull requests): the form shows a note instead
of the branch choice and the commit goes through `propose_change`; the browser lands on the new pull request.
Tools `propose_change`, `set_maintainer_edits`; the pull page has a switch for the author.

## MCP toolset `reviews` (E11.13)

`crates/cove-mcp/src/tools/reviews.rs`, not on by default: `start_review`, `add_review_comment`, `submit_review`,
`list_review_threads`, `reply_to_thread`, `resolve_thread` (`reopen: true` reopens), `request_reviewers`
(`remove: true` takes back) and `update_pull_request_branch` (over `try_update_branch`; conflicts come back as
status `conflict` with files). Comment texts and quoted code are returned as untrusted user content.

## Tests

`cargo test -p cove-core --lib tests::pulls`; with the real git client (the hint in the output of `git push`,
a push and a force push of a head): `cargo test -p cove-test --test pulls_push`.

E11.4 to E11.7: `crates/cove-git/tests/write_merge.rs` (differential tests against git for every style, SHA-1
and SHA-256, stale tips, conflicts), `crates/cove-core/src/tests/pulls_merge.rs` (service rules),
`crates/cove-mcp/tests/pulls_tools.rs` (a pull request opened, inspected and merged through MCP only).

E11.8 to E11.13: `crates/cove-core/src/tests/pulls_reviews.rs` (placement across pushes, force push and rebase
onto a new base, the review state machine, dismissal, stale approvals, filters, requests, notifications),
`review_anchor` unit tests, `crates/cove-mcp/tests/reviews_tools.rs` (a scripted review through MCP).

E11.28: `crates/cove-core/src/tests/pulls_auto_merge.rs`, `crates/cove-mcp/tests/pulls_extras_tools.rs`,
`crates/cove-web/tests/pull_auto_merge.rs`.

E11.29: `crates/cove-core/src/tests/pulls_codeowners.rs` (parsing, precedence, requests, the rule) and the
code-owner case in `crates/cove-mcp/tests/pulls_extras_tools.rs`.

E11.16 to E11.21: see [protection.md](protection.md) (merge blockers, override, the push policy matrix).
