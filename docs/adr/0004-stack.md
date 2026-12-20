# ADR 0004: Stack

Status: accepted (owner, 2026-12-13)

## Decision

| Topic | Choice | Reason |
|---|---|---|
| Language | Rust, edition 2024, MSRV at least ferabido's (1.94 since 2026-12-13: sqlx 0.9, which bundles an SQLite with the fix for RUSTSEC-2026-0459, needs it) | one toolchain with the library; security fixes of dependencies come before an older compiler |
| Runtime and HTTP | tokio, axum, rustls | mature, streaming, HTTP/2 |
| Database | SQLite (bundled, WAL, one writer and a reader pool) through sqlx; PostgreSQL as an option in M47, not earlier | zero setup; SQL kept in a portable subset |
| Migrations | embedded, forward only, run at start after a copy of the database | upgrades without tools |
| git | ferabido library, pinned by revision ([ADR 0002](0002-git-through-the-ferabido-library.md)) | |
| MCP | the official Rust SDK `rmcp`; streamable HTTP and stdio | |
| SSH | russh, inside the process | no OpenSSH needed |
| Jobs and events | persistent queue in SQLite, in-process event bus | no broker |
| Search | SQLite FTS5 for issues; an own trigram index for code (M32) | no search server |
| Configuration | defaults, optional `config.toml`, `COVE_*`, flags; runtime settings in the database. Default listen address `0.0.0.0:3000` | like Gitea; before an administrator exists only health and setup answer |
| License | MIT | like ferabido |
| Binary | one static binary (musl), assets embedded | copy and run |
| Storage | repositories by id; content-addressed file store; S3 as an option in M47 | |
| Crates | prefix `cove-`, binary `ferabido-cove` ([ADR 0007](0007-naming-and-provenance.md)) | |

## Consequences

One process and one data directory are the supported topology. SQLite's single writer bounds write
throughput; transactions stay short and the limit is measured in M47. Dependencies are checked by
cargo-deny (no GPL, AGPL or LGPL).
