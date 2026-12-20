# 1.0 release checklist (E24.11)

The release is the owner's decision. Nothing here tags, publishes or pushes by itself; every item is a
command to run or a fact to confirm, with the document that has the detail. Tick the boxes in the release
pull request.

## Before the last milestone is merged

- [ ] All milestones M00 to M49 are merged and tagged; the GitHub milestone M49 is closed.
- [ ] `scripts/upgrade-check.sh --update`, review and commit the new rows (adds M46, M47, M49).
- [ ] MCP baseline regenerated **after** the last tool change and committed:
      `COVE_DEV_UPDATE_BASELINE=1 cargo test -p cove-mcp --test surface_review` ([mcp/stability.md](../mcp/stability.md)).
      The tools of M46 (packages) and M47 (storage) are in it.
- [ ] MCP reference, snapshots and cost report regenerated:
      `COVE_DEV_UPDATE_DOCS=1 COVE_DEV_UPDATE_SNAPSHOTS=1 cargo test -p cove-mcp --test reference --test schemas --test surface_review`.
      The default tool list is within `DEFAULT_TOOL_LIST_TOKENS` (see [mcp/cost.md](../mcp/cost.md) for the
      recommendation to cut output-schema descriptions).
- [ ] Config reference current: `COVE_DEV_UPDATE_DOCS=1 cargo test -p ferabido-cove --test config_docs`.
- [ ] Authorization sweep regenerated: `COVE_DEV_UPDATE_DOCS=1 cargo test -p cove-mcp --test authorization_sweep`
      and the new entries reviewed ([dev/authorization-sweep.md](../dev/authorization-sweep.md)).

## Quality gates (local, ADR 0006)

1. [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -j 4 -- -D warnings`.
2. [ ] `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --keep-going -j 4`.
3. [ ] MSRV check (`cargo +<msrv> check --workspace --all-targets`).
4. [ ] `cargo deny check`; `scripts/check-no-processes.sh`.
5. [ ] Tests, one crate per call: every crate of the workspace, `cargo test -p cove-test --test architecture`.
6. [ ] `scripts/e2e.sh`, `scripts/mcp-conformance.sh`, `scripts/mcp-oauth-check.sh`, `scripts/woodpecker-e2e.sh`.
7. [ ] Fuzz campaign, a few minutes per target ([fuzz/README.md](../../fuzz/README.md)):
      `COVE_FUZZ_SECONDS=300` on each fuzz test; no finding left open.
8. [ ] Benchmark against Gitea repeated on the release machine ([perf/README.md](../perf/README.md)); no
      scenario slower than Gitea, or the exception written down.

## Security ([security/review-1.0.md](../security/review-1.0.md))

- [ ] No finding above low open; accepted risks R1 to R6 re-read and still accepted.
- [ ] An external review of the self-written WebAuthn, OpenPGP and OAuth code is done, or the owner accepts
      the risk R3 in writing.
- [ ] `SECURITY.md` names a working reporting channel.

## Accessibility and languages

- [ ] Manual screen reader pass done and recorded ([dev/accessibility.md](../dev/accessibility.md)): Orca,
      NVDA, VoiceOver.
- [ ] `scripts/i18n.py check` clean ([dev/translations.md](../dev/translations.md)).
- [ ] Screenshots of the three widths of `scripts/e2e.sh` looked at.

## Upgrade

- [ ] `cargo test -p cove-store upgrades` green; `scripts/upgrade-check.sh` ok.
- [ ] A copy of a real database from the last 0.x tag opened with the release binary: `ferabido-cove doctor` ok,
      sign-in, a clone and an MCP call work. Keep the result in the release notes.
- [ ] Backup and restore round trip on the release binary ([operations/backup.md](../operations/backup.md)).

## Documentation

- [ ] `scripts/docs-check.py` ok (links resolve, every feature has a page).
- [ ] [../README.md](../README.md) index current; changelog written ([../../CHANGELOG.md](../../CHANGELOG.md)).
- [ ] The version in `Cargo.toml` set to `1.0.0` (workspace `version`), `Cargo.lock` updated.

## Release (owner only)

- [ ] Release pull request merged; tag `v1.0.0` and `mcp-baseline-1.0` created and pushed.
- [ ] Binaries and container image built and published; checksums and signatures attached.
- [ ] Release notes: changelog, the upgrade note, the supported versions.
- [ ] The issues #345 to #353 and the milestone are closed.
