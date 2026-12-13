# 11 – Risks and decisions

## Owner decisions

Collected by issue E01.4 and answered on 2026-12-13.

| Question | Decision | Recorded in |
|---|---|---|
| Name | `rgit-cove` (chosen 2026-12-03, confirmed); crates `cove-*`. The earlier drop-in plan is archived as `rgit-cove-dropin` | ADR 0007 |
| License | MIT | ADR 0004, `LICENSE` in M00 |
| Scope | Own data model, no drop-in; Gitea-compatible REST API as planned in M27 and M28 | ADR 0001 |
| Stack | tokio, axum, SQLite first, PostgreSQL as an option in M47 | ADR 0004 |
| Web UI technique | Server-rendered and lean, no Node.js build | ADR 0005 |
| Default listen address | All interfaces, `0.0.0.0:3000` | ADR 0004 |
| Reading rules | git's sources and Forgejo from v9 are not read; Gitea, Gogs and act_runner may be read and ported with a notice | ADR 0007 |
| Issues in the public rgit repository for epic E02 | Allowed, worded neutrally, without mention of this project | [04](04-git-integration.md) |
| Backup of unpushed milestone work | None beyond local commits and the workstation's normal backup | ADR 0006 |

## Decided later

| Question | Proposal | When |
|---|---|---|
| Windows as a server platform | Not planned | after 0.3 |
| Which MCP clients must work at 0.1 | Claude Code and Claude Desktop tested; others by the conformance checks | M09 |
| Public release of the project | Open; nothing in the plan prevents it | before 1.0 |

## Risks

| Risk | Effect | Measure |
|---|---|---|
| The library work (M01, M05) is larger than estimated or collides with rgit's own roadmap | M03 and M06 wait | M01 is the second milestone, so the risk shows early; M02 does not depend on it and can be done meanwhile |
| rgit has no stable API yet | Breakage when the pin moves | Pin by revision, bump deliberately, one crate (`cove-git`) absorbs changes |
| Bugs in rgit corrupt repositories or serve wrong data | Data loss | rgit's conformance gate, client matrices and differential tests here, `doctor`, backups; integrity check on a schedule |
| Performance claims fail | The main selling point is gone | Budgets from M06, first benchmark against Gitea in M09, gate in M49 |
| The MCP specification changes | Rework of transport and authorization | One crate, the official SDK, the revision pinned by ADR, conformance checks in CI |
| The tool surface grows until clients drown in it | Worse agent results | Toolsets with a small default, token cost budget, design guide, review at 1.0 |
| Prompt injection through repository content | An agent is steered by an attacker | [08](08-security.md): data delimiting, scopes, confirmations, audit trail |
| Scope: 329 issues, several XL | Years of work | Ordered by importance; every release (0.1, 0.2, 0.3) is useful alone; the long tail (M43–M48) can be cut |
| SQLite's single writer under heavy write load | Latency peaks | Short transactions, one writer queue, measured in M47; PostgreSQL as the option |
| act_runner and Gitea API compatibility are moving targets | Rework | Pinned versions, contract checks, recorded payloads |
| Local-only work until a milestone is complete | Loss of days of work on a disk failure | Accepted by the owner; milestones stay small |
| Parallel agents on one milestone conflict | Lost time | Dependency order in the plan, worktrees, one lead who integrates |
| Clean-room rules are broken by reading GPL code | License taint | PROVENANCE.md, the reading rules in CLAUDE.md, cargo-deny |
