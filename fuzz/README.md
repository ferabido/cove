# Fuzzing (E20.9)

The fuzz targets of ferabido-cove are **ordinary tests** that run on the stable toolchain, with no extra tool
and no extra dependency: a deterministic mutator ([`kit.rs`](kit.rs)) takes the corpus files of a target,
changes them (bit flips, inserts, deletions, repeated chunks, splices, dictionary words of the format,
truncation, random bytes) and calls the target until a time budget is spent. A target is a function that
must never panic or hang and must keep the invariant written in its test (for example: "whatever the
Markdown, the HTML is harmless", "a signature never verifies a payload nobody signed").

| Target | Where | What is fed |
|---|---|---|
| Markdown and sanitizer | `crates/cove-markup/tests/fuzz.rs` | Markdown/HTML text in the three render modes; invariant: no script, handler or dangerous URL in the output |
| Highlighter | same | source text in every language; invariant: only `span` elements with a class |
| CBOR, WebAuthn answers | `crates/cove-core/src/tests/fuzz.rs` | CBOR bytes; registration and assertion JSON; invariant: no acceptance in another context |
| OpenPGP keys and signatures | same | armored keys and signatures; invariant: nothing verifies a payload nobody signed |
| TOTP input | same | codes and secrets |
| Names, branches, paths | `crates/cove-core/src/tests/fuzz_parsers.rs` | text; invariant: an accepted path cannot leave the tree, an accepted name is safe in paths and refs |
| git command lines, resource URIs, references, LFS pointers, mail, remote URLs, OAuth client documents, SSH keys | same | text and bytes; invariant: remote URLs carry no credentials |
| Tool arguments | `crates/cove-mcp/tests/fuzz_tool_arguments.rs` | schema-shaped arguments with replaced values for every tool, through the MCP endpoint; invariant: no internal error |
| API input | `crates/cove-api/tests/fuzz_input.rs` | every operation of the API description with hostile path parameters, queries and bodies; invariant: no 5xx |
| Configuration | `crates/ferabido-cove/tests/fuzz_config.rs` | TOML files and `COVE_*` values; invariant: loads or errors |
| Redirect target | `crates/cove-auth-web/src/fuzz_tests.rs` | the `redirect` query value; invariant: a path on this site |

The diff model has no parser of its own to fuzz (the diff comes from the library, the patch input is
checked by the library's apply, reached through the `apply_patch` tool argument target above).

## Running

```sh
cargo test -p cove-markup --test fuzz                     # 2 seconds per target by default
COVE_FUZZ_SECONDS=300 cargo test -p cove-core --lib tests::fuzz   # a longer campaign
COVE_FUZZ_SEED=42 cargo test ...                          # another starting point; the default is fixed
```

The default budget is short on purpose (the targets are part of the normal test run of their crate);
`COVE_FUZZ_SECONDS` sets the budget per target. A run prints the number of cases. The tool and API targets
run at least 4 seconds.

## When a target finds something

The failure message names the target, the seed and the input as hex; the input is also saved to
`target/fuzz-crashes/<target>-<hash>.bin`. Fix the bug, then copy that file into the corpus directory of
the target (`crates/<crate>/fuzz-corpus/<target>/`) so it stays a regression test, and note the finding in
`docs/security/review-1.0.md`.

## The corpus

`crates/<crate>/fuzz-corpus/<target>/` holds the seeds: small valid and hostile examples of the format.
Add a file there to teach a target a new shape. Keep files small (a few hundred bytes) and free of real
data.

## cargo-fuzz

A coverage-guided run with `cargo-fuzz` (libFuzzer) needs the nightly toolchain and is not part of the
test suite. To try it, make a `fuzz/Cargo.toml` outside the workspace (the workspace members are
`crates/*`, so `fuzz/` is not one), with one `fuzz_target!` per function above, and point it at the same
corpus directories. This is documented rather than shipped: the stable targets above run in every
environment, and found nothing a coverage-guided run was needed for in the first campaign.

## First campaign (2026-12-17)

One local run per target with `COVE_FUZZ_SECONDS=60` (debug build, seed 1592639710), machine-dependent counts:

| Target | Cases | Result |
|---|---|---|
| Markdown / highlighter | 27,153 / 12,175 | no finding |
| TOTP, WebAuthn, CBOR, OpenPGP | 1.6 M, 5.7 M, 36.5 M, 0.35 M | one finding: integer overflow in the TOTP skew range for an extreme step (fixed, saturating arithmetic) |
| Names, paths, references, commands, mail, OAuth documents, remote URLs | 4 to 30 M each | no finding |
| MCP tool arguments | 19,405 calls | no finding |
| REST input | 60,913 requests | no 5xx |
| Configuration | 355,104 | no finding |
| Redirect target | 34.0 M | no finding |

The review also found a flaw by reading, not by fuzzing: OpenPGP subpackets were read from the unhashed
area (fixed, see `docs/security/review-1.0.md`). The fuzz target now asserts that nothing forged verifies.
