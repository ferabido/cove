# 11 – Risks and decisions

## Owner decisions

Collected by issue E01.4 and answered on 2026-12-13.

| Question | Decision | Recorded in |
|---|---|---|
| Name | `ferabido-cove` (chosen 2026-12-03, confirmed); crates `cove-*`. The earlier drop-in plan is archived as `ferabido-cove-dropin` | ADR 0007 |
| License | MIT | ADR 0004, `LICENSE` in M00 |
| Scope | Own data model, no drop-in; Gitea-compatible REST API as planned in M27 and M28 | ADR 0001 |
| Stack | tokio, axum, SQLite first, PostgreSQL as an option in M47 | ADR 0004 |
| Web UI technique | Server-rendered and lean, no Node.js build | ADR 0005 |
| Default listen address | All interfaces, `0.0.0.0:3000` | ADR 0004 |
| Reading rules | git's sources and Forgejo from v9 are not read; Gitea, Gogs and act_runner may be read and ported with a notice | ADR 0007 |
| Issues in the public ferabido repository for epic E02 | Allowed, worded neutrally, without mention of this project | [04](04-git-integration.md) |
| Backup of unpushed milestone work | None beyond local commits and the workstation's normal backup | ADR 0006 |

## Decided during the work

| Date | Decision | Why |
|---|---|---|
| 2026-12-15 | German texts exist in both forms of address, informal (du) and formal (Sie), chosen per user with an instance default (E08.11, M39) | Owner decision: the form of address is a setting, and everything stays multilingual. |
| 2026-12-15 | The mailer (E13.3) has an SMTP transport (STARTTLS or TLS, `PLAIN` and `LOGIN`) and a log transport for development, and **no sendmail transport**. Mail is sent only by `mail.send` jobs. The tests use an in-process SMTP sink (`cove-test`) instead of a mail catcher container | Sendmail starts a child process, which the server never does (`scripts/check-no-processes.sh`); an administrator who has only a local MTA points `mail.host` at it (`mail.security = none`, port 25). The in-process sink needs no Docker and can refuse STARTTLS or a login on demand. The SMTP client is `lettre` with rustls (ring) and the system trust store, without native-tls (cargo-deny: only `0BSD` of its quoted-printable dependency was added to the allowed licences) |
| 2026-12-15 | Background jobs (E01.11) move from M06 to M26, and M26 (notifications and mail) comes next, before M06 | M06 and M07 wait for the library work of M05 in ferabido; the job queue needs no library work and unblocks M26, M36 and M39. Notification e-mails for pull requests and reviews get their templates now and their triggers with the pull request milestones |
| 2026-12-15 | `git-upload-archive` over SSH moves from E06.9 (M08) to E15.3 (M29, archive downloads); the REST endpoints for issue extras (E09.13) move from M33 to M35 (after the issue API of M28) and depend on the issue API E09.7 | Both needed something that comes later (the library's archive call in M05, the REST framework in M27); M08 and M33 can start now |
| 2026-12-15 | M01 (ferabido library I) is closed as delivered by ferabido#988 (in-process upload-pack and receive-pack, `ferabido::serve`, CLI and library on one pack path) and proven by M03's client matrix in cove. What #988 did not take: the `proc_receive` callback (new issue E02.15, before the AGit flow E11.33 in M42), push certificates and per-call setting overrides (not needed; namespace and hidden references come from the handle and its configuration) | The ferabido maintainers delivered the serving path in their own shape; cove needs only `proc_receive` from the rest, and only for M42 |
| 2026-12-14 | The serving API of M01 comes from ferabido#986 (`ferabido::serve::{upload_pack, receive_pack}`, `Cancel` per request, `ReceiveHooks`), which the ferabido maintainers bring to ferabido main themselves; cove plans against that API and builds against ferabido main once it is merged. cove owns, not ferabido: the blocking calls on a bounded serving lane (never on the async runtime), `catch_unwind` per request, `Cancel` on disconnect and deadline, permissions and protected branches in the hook callbacks. The limits of the library receive-pack (no `proc-receive`, `updateInstead`, push certificates, `receive.autogc`, reflog for pushed references) are accepted for M03; only `proc-receive` is needed later (AGit flow, E11.33 in M42) and was requested on ferabido#986 | The library and the command line of ferabido share one code path; changes to the API stay small, so M03 needs no further ferabido work |
| 2026-12-13 | M22 (web: issues) follows M19; Markdown rendering (E07.13) and syntax highlighting (E07.14) move from M20 to M22 | The issue page needs Markdown; both are independent of git, while M20 waits for transport and the ferabido library work |
| 2026-12-13 | MSRV 1.94 instead of ferabido's 1.88 | sqlx 0.9 needs it, and only sqlx 0.9 bundles an SQLite with the fix for RUSTSEC-2026-0459 (ADR 0004) |
| 2026-12-13 | The repository issues E05.1, E05.2, E05.3 and E06.1 moved from M03 to M02; M03 is now "Git over HTTP" only. Order of work: M02, M04, then M01 and M03 | M01 needs commits in the public ferabido repository, and publishing them waits for the owner and for ferabido's own integration; M04 depends only on the repository service, not on git transport. Decided by the lead while the owner was away |
| 2026-12-13 | ID tokens are signed with ES256 only (via `ring`); RS256 is not offered although OpenID Connect Discovery requires it in `id_token_signing_alg_values_supported` | `ring` signs RSA only from an existing PKCS#8 key and cannot generate one, and the `rsa` crate (the only pure-Rust generator) has RUSTSEC-2023-0071, so no deny-clean RSA key generation exists. Relying parties that accept only RS256 cannot use this instance; ES256-capable ones work. Revisit when a clean generator exists |
| 2026-12-13 | While M01 waits, the work continues with M10, M11 and M12, which need no library work. Deploy keys (E05.7) moved to M08 and build on access check v1; closing keywords from commits (E10.8) moved to M13. M10 tests the access function over MCP, the transports test it in M03 and M08 | Every milestone after M04 except M10–M12 needs ferabido library work (M01 or M05); E05.7 needs git over SSH and E10.8 the receive hooks of M03 |
| 2026-12-13 | The owner asked for the web UI earlier and for parallel work: M12 (issues) and M19 (web shell and sign-in) run in parallel with M11, each on its own branch, merged in the order M11, M12, M19. Sessions (E03.16) moved from M18 to M19, which needs them for sign-in. The order of work is written in `plan/plan.txt` (`! order`) and the issue check follows it | A visible UI before the git transport exists; the services are ready for it |

## Decided later

| Question | Proposal | When |
|---|---|---|
| Windows as a server platform | Not planned | after 0.3 |
| Which MCP clients must work at 0.1 | Claude Code and Claude Desktop tested; others by the conformance checks | M09 |
| Public release of the project | Open; nothing in the plan prevents it | before 1.0 |

## Risks

| Risk | Effect | Measure |
|---|---|---|
| The library work (M01, M05) is larger than estimated or collides with ferabido's own roadmap | M03 and M06 wait | M01 is the second milestone, so the risk shows early; M02 and M04 do not depend on it and are done meanwhile |
| ferabido has no stable API yet | Breakage when the pin moves | Pin by exact version, bump deliberately, one crate (`cove-git`) absorbs changes |
| Bugs in ferabido corrupt repositories or serve wrong data | Data loss | ferabido's conformance gate, client matrices and differential tests here, `doctor`, backups; integrity check on a schedule |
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
