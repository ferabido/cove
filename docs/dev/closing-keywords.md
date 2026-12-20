# Closing keywords and commit references (E10.8)

A push can close issues and add entries to their timelines. Code: `crates/cove-core/src/issues/closing.rs`
(what a message says), `commit_refs.rs` (the job and the timeline entries), migration `0070`.

## Flow

1. The push publishes `Event::RepositoryPushed`. The notification subscriber (`notifications::process`)
   calls `issues::on_commit_push`, which queues the job `issues.commit_refs` (`issues::COMMIT_REFS_JOB`)
   when the push changed a branch (tags and deletions queue nothing). The job is unique per push (repository
   plus the reference changes), so delivering the event twice queues it once. Nothing runs in the push request.
2. The handler (`issues::run_commit_refs_job`, registered in `ferabido_cove::jobs::registry`) lists the **new
   commits** of every pushed branch: for an updated branch `old..new`; for a new branch what the default
   branch does not have (on the default branch itself: everything). Default branch first, oldest commit
   first, each commit once even when several branches carry it.
3. For every issue a commit message names, the pusher must be able to **read** it (`get_issue` as the
   pusher; a stranger creates nothing and learns nothing). Then:
   - commit on the default branch **with a keyword**: `close_issue` / `reopen_issue` **as the pusher**, so
     the rules of those functions decide (author or writer, archived repository, open dependencies);
   - anything else: only a `commit_referenced` entry.
4. A refusal (`Forbidden`, `Conflict`, ...) is skipped silently for the pusher: it is logged at debug level
   (`closing skipped` / `reference skipped`) and the plain reference stays.

## Keywords (after Gitea's defaults, MIT, see THIRD-PARTY-NOTICES.md)

Close: `close closes closed fix fixes fixed resolve resolves resolved`. Reopen: `reopen reopens reopened`.
Case-insensitive. A keyword is a whole word followed by an optional `:`, white space and `#12` or
`owner/repo#12`; each reference has its own keyword (`fixes #1, #2` closes #1 and mentions #2); when a message
names a target several times the last keyword wins. Code spans are **not** skipped in commit messages. See the
module documentation of `closing.rs`.

## The entry, idempotency

One `issue_timeline` row of kind `commit_referenced` per (issue, repository of the commit, commit id): the
unique index of migration 0070. `body` is the commit id, `old_value` its summary line, `new_value` the action
(`reference`, `close`, `reopen`), `ref_repo_id` the repository. So:

- the same commit pushed to a second branch, or the same push handled twice, adds nothing;
- a commit first seen on a feature branch (`reference`) that later reaches the default branch (a merge or
  fast-forward) is **upgraded** and then acts: the keyword closes the issue;
- once an entry says `close` or `reopen` the commit is finished: pushing it again does not close an issue
  that was reopened by hand.

The service writes the effect first and the entry second; a crash in between repeats a no-op.

## Visibility

`list_timeline` shows the entry only to actors who may read the **code** of the commit's repository (as for
`referenced` entries, a private repository leaks nothing). The MCP timeline item carries `commit`
(`repository`, `id`, `summary`, `action`); the web page shows "closed this in a commit" etc.

## Limits and rules

- At most **500 commits per push** (`issues::MAX_COMMITS_PER_PUSH`, all branches together, default branch
  first); the rest is not scanned and a warning is logged. At most 50 distinct issues per message.
- Pull requests are never closed by a keyword (E11.5 closes issues on merge); they only get the reference.
- The pusher's **own** rights apply, not the scopes of the token used for the push. A deploy key (no user)
  acts as the server, on issues of the repository it pushed to only.
- Permission is checked when the job runs, not when the commit was made.

## Tests

`crates/cove-core/src/tests/commit_refs.rs` (every keyword, reopen, other branch, upgrade and idempotency,
cross-repository and permission failures, visibility) and `crates/cove-test/tests/closing_keywords.rs` (real
`git push`, the worker pool).
