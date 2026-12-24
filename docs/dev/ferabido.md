# ferabido as a dependency

`cove-git` is the only crate that depends on ferabido (ADR 0002). `crates/cove-test/tests/architecture.rs`
checks this over `cargo metadata`; it also checks that only `cove-store` depends on `sqlx`.

## The pin

ferabido comes from [crates.io](https://crates.io/crates/ferabido-lib). The root `Cargo.toml` pins four
packages in `[workspace.dependencies]`, all with the same exact version (`=x.y.z`):

- `ferabido` (package `ferabido-lib`): the library facade, imported as `ferabido`.
- `ferabido-server`: the wire protocol.
- `ferabido-porcelain`: the signature headers of a raw commit, also for objects still in a push quarantine.
- `ferabido-ingest`: the reachability walk of the library's own receive-pack.

The versions are exact because ferabido is 0.x, and because the last three are internal crates of ferabido without
an API promise. `Cargo.lock` is committed. cargo-deny allows no git sources (`deny.toml`), so a pin by revision
does not pass the check.

## Moving the pin

1. Edit the four versions in the root `Cargo.toml`.
2. `cargo update -p ferabido-lib` (this moves every ferabido package in the lock file).
3. Run the targeted tests: `cargo test -p cove-git` and `cargo test -p cove-test --test architecture`.
4. Commit `Cargo.toml` and `Cargo.lock` together. The commit message names the new ferabido version.

`ferabido-cove --version` prints the version of `ferabido-lib` from `Cargo.lock`.

## Working on both repositories at once

Point cargo at a local ferabido checkout with a patch table in `.cargo/config.toml` in the root of this
repository. The file is in `.gitignore` and is never committed:

```toml
[patch.crates-io]
ferabido-lib = { path = "../ferabido/crates/ferabido-lib" }
ferabido-server = { path = "../ferabido/crates/ferabido-server" }
ferabido-porcelain = { path = "../ferabido/crates/ferabido-porcelain" }
ferabido-ingest = { path = "../ferabido/crates/ferabido-ingest" }
```

The checkout must have the pinned version: cargo ignores a patch whose version does not match (with a warning).

Relative paths in a config file are relative to the directory that contains `.cargo`, so the example
assumes the two repositories are siblings; absolute paths work too. The other ferabido crates are found
through the checkout.

Notes:

- The checkout must contain `crates/ferabido-lib` (check out the revision or branch you work on; an old
  local `main` may not have it).
- While the patch is active, cargo drops the registry entries of ferabido from `Cargo.lock`. Do not commit that
  change: remove the patch and `git checkout Cargo.lock` before committing.
- Library work happens in the ferabido repository under its rules (CLAUDE.md, section "ferabido"); land it there
  first; the pin moves when a release with the change is on crates.io.
