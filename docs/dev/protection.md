# Branch and tag protection (E11.16 to E11.21, E24.6)

Rules per repository say who may change which references and what a pull request needs before it merges.
The service is `cove_core::protection`; the data is in `ref_protection_rules` and `ref_protection_allows`
(migration 0086, `cove-store::protection`).

## Rules

A rule has a `kind` (`branch` or `tag`), a glob `pattern` (unique per repository and kind) and these settings:

| Setting | Meaning |
|---|---|
| `restrict_push` | direct changes only by `push_allow` |
| `require_pull_request` | direct changes only by `push_allow`; everybody else goes through a pull request |
| `push_allow` | users, teams of the owning organization, roles `write` and `admin` |
| `allow_force_push`, `allow_deletion` | lift the otherwise absolute bans (also for the push list) |
| `enforce_admins` | administrators are bound too |
| `required_approvals`, `dismiss_stale_approvals`, `block_on_changes_requested` | review conditions of a merge |
| `restrict_merge`, `merge_allow` | who may merge |
| `required_contexts`, `require_up_to_date` | status conditions (`*` also crosses `/`) |

Glob: `*` within a path segment, `**` across segments, `?` one character. When several rules match, the most
specific one governs alone (no wildcard first, then more literal characters, fewer wildcard characters, the
older rule); rules never add up. Administrators of the repository and of the instance are exempt unless
`enforce_admins`; `Actor::System` is never bound. Tag rules allow only `push_allow` and administrators to
create, move or delete matching tags; branch-only settings on a tag rule are `Invalid`. Limits: 100 rules per
repository, patterns of 255 characters, 100 entries per list, 50 contexts, 20 approvals.

Rules are managed by repository administrators (`create_protection_rule` and friends; publishes
`RepositoryUpdated` with `"protection"`).

## One check for every way in

`protection::check_ref_change(ctx, actor, repo, reference, PushAction)` is the single decision for a direct
reference change (`Create`, `Update`, `ForceUpdate`, `Delete`). Callers:

- the pre-receive hook of HTTP and SSH pushes (`git_receive.rs`), which sees quarantined objects and
  classifies an update as force push with `PushContext::is_ancestor` (the library's `ferabido_ingest::unreached`);
  a refusal is the text the git client prints after `remote:`;
- every writing service through `code_write::protect()` (commit, patch, branch, tag; a rename is a delete plus
  a create), followed by the older `RefProtection` extension hook;
- later the fork sync (M15).

`explain_ref_change` returns the same decision as data (`explain_protection` tool). Refusals are
`Error::Conflict` with the codes `push_restricted`, `pull_request_required`, `force_push_blocked`,
`deletion_blocked` and `protected_tag`.

## Merges

A merge is not a direct push, so it is judged by the blockers of `pulls::blockers`, in this order:
`merge_restricted`, `approvals_required`, `changes_requested`, `status_missing`, `status_failed`,
`status_pending`, `not_up_to_date`. Approvals count from reviewers with write access, on the current head when
`dismiss_stale_approvals`. Statuses come from the combined status of the head commit (M16). `get_pull_request`
returns the blockers of an open pull request (`blockers`), the web merge box lists them, `explain_protection`
with `pull` explains them with the counts and says whether the caller may override.

Override: `merge_pull_request` with `override_protection` is accepted for an administrator the rule does not
bind (otherwise `Conflict override_not_allowed`). It merges despite the blockers, writes the timeline event
`pull_merge_overridden` naming them and logs a warning. Without the flag the first blocker is the error.

## Tests

- `cargo test -p cove-core --lib tests::protection` (rules, precedence, every setting, merge blockers, override);
- `cargo test -p cove-mcp --test protection_tools` (each tool);
- `cargo test -p cove-test --test push_policy_matrix`: the generated matrix of interface (HTTP, SSH, MCP),
  role (administrator, writer, listed user, reader) and rule (open, locked, pull request only, tags) against
  one oracle; the acceptance test of the milestone. SSH needs the `ssh` binaries and skips without them;
- `cargo test -p cove-test --test agent_scenarios`: bootstrap, organization, team, repository, commit, pull
  request, review, status, protected merge and the issue closed by it, through MCP only.
