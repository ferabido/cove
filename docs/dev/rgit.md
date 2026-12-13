# rgit as a dependency

`cove-git` is the only crate that depends on rgit (ADR 0002). `crates/cove-test/tests/architecture.rs`
checks this over `cargo metadata`; it also checks that only `cove-store` depends on `sqlx`.

## The pin

The root `Cargo.toml` pins two packages of `https://github.com/BaamStudios/rgit` by revision in
`[workspace.dependencies]`:

- `rgit` (package `rgit-lib`): the library facade, imported as `rgit`.
- `rgit-server`: the wire protocol.

Both carry the same `rev`. `Cargo.lock` is committed.

## Moving the pin

1. Edit both `rev` values in the root `Cargo.toml`.
2. `cargo update -p rgit-lib` (this moves every rgit package in the lock file).
3. Run the targeted tests: `cargo test -p cove-git` and `cargo test -p cove-test --test architecture`.
4. Commit `Cargo.toml` and `Cargo.lock` together. The commit message names the new rgit revision.

## Working on both repositories at once

Point cargo at a local rgit checkout with a patch table in `.cargo/config.toml` in the root of this
repository. The file is in `.gitignore` and is never committed:

```toml
[patch."https://github.com/BaamStudios/rgit"]
rgit-lib = { path = "../rgit/crates/rgit-lib" }
rgit-server = { path = "../rgit/crates/rgit-server" }
```

Relative paths in a config file are relative to the directory that contains `.cargo`, so the example
assumes the two repositories are siblings; absolute paths work too. The other rgit crates are found
through the checkout. Verified with `cargo check -p cove-git`: it builds the local sources instead of the
pinned revision.

Notes:

- The checkout must contain `crates/rgit-lib` (check out the revision or branch you work on; an old
  local `main` may not have it).
- While the patch is active, cargo drops the git entries of rgit from `Cargo.lock`. Do not commit that
  change: remove the patch and `git checkout Cargo.lock` before committing.
- Library work happens in the rgit repository under its rules (CLAUDE.md, section "rgit"); land it there
  first, then move the pin.
