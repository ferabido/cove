# ADR 0002: git only through the ferabido library

Status: accepted (owner, 2026-12-13)

## Context

Gitea starts the `git` program for every operation and parses its output. That costs a process per
operation, needs git installed in a matching version, makes cancellation and limits hard and prevents
caches shared between requests. ferabido is a clean-room reimplementation of git in Rust with a library facade
whose repository handle can be shared between threads.

## Decision

Every git operation is a call into the ferabido library inside the server process, on a cached, shared
`Repository` handle. The server starts no `git`, no `ferabido` and no other program. A CI check enforces this;
the only exception is the opt-in feature "custom hook scripts" (M48).

`cove-git` is the only crate that depends on ferabido. ferabido is pinned by exact version from crates.io
(until 2026-12-24: by revision of its repository).

What the library lacks (in-process serving, tree editor and `commit_tree`, last commit per path, archives,
in-memory picks, patch application, a pluggable connector) is added to ferabido, in the ferabido repository and
under its rules. These issues form epic E02; M01 and M05 are milestones in the ferabido repository. There is no
fallback through child processes.

## Consequences

- No installation requirement, cancellation and deadlines for every operation, shared caches, hooks as Rust
  callbacks, merges without work trees.
- Two early milestones are work in another repository; milestones that need them wait.
- A bug in ferabido is a bug in the server: differential tests against git and client matrices are mandatory.
- git remains a dependency of the tests only.
