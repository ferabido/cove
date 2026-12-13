# 11 – Risks and open questions

## Open questions for the owner

Collected by issue E01.4 in M00. Until answered, the proposal applies.

| # | Question | Proposal |
|---:|---|---|
| 1 | License of rgit-server | MIT, like rgit |
| 2 | The name: rgit already has a crate `rgit-server` (wire protocol). Rename one of them? | Keep the product name; crates here are `rgs-*`, the binary is `rgit-server`. Renaming rgit's crate (for example to `rgit-serve`) would remove the confusion but is a change in the public repository |
| 3 | Future of rgit-cove (drop-in plan, 217 issues, no code) | Archive it; its Gitea inventory stays a reference |
| 4 | May requirement issues for E02 be filed in the public rgit repository? | Yes, worded without reference to this private project |
| 5 | Is the Gitea-compatible REST API wanted, and this late (M27)? | Yes; earlier only if a tool that needs it becomes important |
| 6 | PostgreSQL at all? | Yes, as an option in M47; SQLite stays the default |
| 7 | Windows as a server platform | Not planned; decide after 0.3 |
| 8 | Default listen address | All interfaces, like Gitea; nothing but health and setup answers before an administrator exists |
| 9 | Which MCP clients must work at 0.1 | Claude Code and Claude Desktop tested; others by the conformance checks |
| 10 | Backup of unpushed milestone work (the rule forbids work-in-progress pushes) | A `git bundle` of the milestone branch to the NAS at the end of each working day |
| 11 | Public release of the project later | Open; nothing in the plan prevents it |

## Risks

| Risk | Effect | Measure |
|---|---|---|
| The library work (M01, M05) is larger than estimated or collides with rgit's own roadmap | M03 and M06 wait | M01 is the second milestone, so the risk shows early; M02 does not depend on it and can be done meanwhile |
| rgit has no stable API yet | Breakage when the pin moves | Pin by revision, bump deliberately, one crate (`rgs-git`) absorbs changes |
| Bugs in rgit corrupt repositories or serve wrong data | Data loss | rgit's conformance gate, client matrices and differential tests here, `doctor`, backups; integrity check on a schedule |
| Performance claims fail | The main selling point is gone | Budgets from M06, first benchmark against Gitea in M09, gate in M49 |
| The MCP specification changes | Rework of transport and authorization | One crate, the official SDK, the revision pinned by ADR, conformance checks in CI |
| The tool surface grows until clients drown in it | Worse agent results | Toolsets with a small default, token cost budget, design guide, review at 1.0 |
| Prompt injection through repository content | An agent is steered by an attacker | [08](08-security.md): data delimiting, scopes, confirmations, audit trail |
| Scope: 329 issues, several XL | Years of work | Ordered by importance; every release (0.1, 0.2, 0.3) is useful alone; the long tail (M43–M48) can be cut |
| SQLite's single writer under heavy write load | Latency peaks | Short transactions, one writer queue, measured in M47; PostgreSQL as the option |
| act_runner and Gitea API compatibility are moving targets | Rework | Pinned versions, contract checks, recorded payloads |
| Local-only work until a milestone is complete | Loss of days of work on a disk failure | Question 10 |
| Parallel agents on one milestone conflict | Lost time | Dependency order in the plan, worktrees, one lead who integrates |
| Clean-room rules are broken by reading GPL code | License taint | PROVENANCE.md, the reading rules in CLAUDE.md, cargo-deny |
