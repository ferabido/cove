# ferabido as a dependency

`cove-git` is the only crate that depends on ferabido (ADR 0002). `crates/cove-test/tests/architecture.rs`
checks this over `cargo metadata`; it also checks that only `cove-store` depends on `sqlx`.

## The pin

The root `Cargo.toml` pins two packages of `https://github.com/ferabido/ferabido` by revision in
`[workspace.dependencies]`:

- `ferabido` (package `ferabido-lib`): the library facade, imported as `ferabido`.
- `ferabido-server`: the wire protocol.

Both carry the same `rev`. `Cargo.lock` is committed.

## Moving the pin

1. Edit both `rev` values in the root `Cargo.toml`.
2. `cargo update -p ferabido-lib` (this moves every ferabido package in the lock file).
3. Run the targeted tests: `cargo test -p cove-git` and `cargo test -p cove-test --test architecture`.
4. Commit `Cargo.toml` and `Cargo.lock` together. The commit message names the new ferabido revision.

## Working on both repositories at once

Point cargo at a local ferabido checkout with a patch table in `.cargo/config.toml` in the root of this
repository. The file is in `.gitignore` and is never committed:

```toml
[patch."https://github.com/ferabido/ferabido"]
ferabido-lib = { path = "../ferabido/crates/ferabido-lib" }
ferabido-server = { path = "../ferabido/crates/ferabido-server" }
```

Relative paths in a config file are relative to the directory that contains `.cargo`, so the example
assumes the two repositories are siblings; absolute paths work too. The other ferabido crates are found
through the checkout. Verified with `cargo check -p cove-git`: it builds the local sources instead of the
pinned revision.

Notes:

- The checkout must contain `crates/ferabido-lib` (check out the revision or branch you work on; an old
  local `main` may not have it).
- While the patch is active, cargo drops the git entries of ferabido from `Cargo.lock`. Do not commit that
  change: remove the patch and `git checkout Cargo.lock` before committing.
- Library work happens in the ferabido repository under its rules (CLAUDE.md, section "ferabido"); land it there
  first, then move the pin.
