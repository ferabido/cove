# MCP stability policy

What clients of the MCP server can rely on from version 1.0 on. The frozen contract is
[`crates/cove-mcp/baseline/1.0.json`](../../crates/cove-mcp/baseline/1.0.json); the full schemas are the
snapshots in [`crates/cove-mcp/snapshots/`](../../crates/cove-mcp/snapshots/). The review that led to the
freeze: [review-1.0.md](review-1.0.md). What the surface costs a model's context: [cost.md](cost.md).

## What is frozen

For every tool of the 1.0 baseline:

- the **name**, the **toolset** it belongs to and its **effect** (read, write, destructive);
- every **input property** of the baseline: name and shape (type, or the definition it refers to);
- the set of **required inputs**: an input never becomes required;
- every **output property** of the baseline: name and shape;
- the **meaning** of arguments and results, the error codes of `docs/mcp/design.md` and the confirmation
  rule of destructive tools.

## What may change in a minor version

- New tools, new toolsets, new prompts and resources.
- New **optional** inputs; new values of an enumerated input; wider bounds.
- New output properties, new values of an enumerated output (clients must treat unknown values as
  "other"), new error `code`s for new situations.
- Rewording of descriptions and titles. Descriptions are guidance for a model, not a contract.
- The default tool list may grow, but stays within `DEFAULT_TOOL_LIST_TOKENS` (checked by a test).
  Which toolsets are on by default is an instance setting.

## What needs a new major version

Removing or renaming a tool, moving it to another toolset, changing its effect, removing or retyping an
input or output property, making an input required, changing what a result means.

## Deprecation

A tool that is going away is marked in its description (`Deprecated: use <tool>.`), keeps working for at
least one minor version, and is listed in the changelog. It is removed only in the next major version.

## How it is enforced

The test `the_tool_surface_keeps_the_frozen_1_0_contract` (`crates/cove-mcp/tests/surface_review.rs`)
compares the registry with the baseline and fails on anything of the list above. The schema snapshot test
still fails on every schema difference, so compatible changes are reviewed as diffs.

Freezing is done by the release owner, once, after the last milestone before 1.0 has merged:

```sh
COVE_DEV_UPDATE_BASELINE=1 cargo test -p cove-mcp --test surface_review
git add crates/cove-mcp/baseline/1.0.json && git tag mcp-baseline-1.0   # at the release
```

A later major version adds `baseline/2.0.json` and keeps `1.0.json` for the changelog. Never regenerate a
released baseline to make a test pass.

## Protocol revision

The MCP protocol revision is pinned ([ADR 0008](../adr/0008-mcp-protocol-revision.md)); moving to a newer
revision is a minor change as long as the surface above is unchanged and older clients still negotiate.
