# Common commands. Run `just` to list them. Policy: docs/dev/README.md (only targeted tests locally).

default:
    @just --list

# Build the whole workspace.
build:
    cargo build --workspace

# Run the server (arguments are passed to the binary, e.g. `just run serve`).
run *args:
    cargo run -p rgit-cove -- {{args}}

# Run the targeted tests of one crate: `just test-one cove-core repository::create`.
test-one crate filter="":
    cargo test -p {{crate}} {{filter}}

# Format the workspace.
fmt:
    cargo fmt --all

# Check formatting without changing files (what CI runs).
fmt-check:
    cargo fmt --all --check

# Clippy for one crate (before every commit, for the touched crates).
clippy crate:
    cargo clippy -p {{crate}} --all-targets -- -D warnings

# Clippy for the whole workspace (what CI runs).
clippy-all:
    cargo clippy --workspace --all-targets -- -D warnings

# Licenses, advisories, bans and sources (needs cargo-deny).
deny:
    cargo deny check

# Fail when server code starts a program.
no-processes:
    scripts/check-no-processes.sh

# Compile on the minimum supported Rust version (needs `rustup toolchain install 1.94`).
msrv:
    cargo +1.94 check --workspace

# Regenerate generated documentation (needs the config_docs test of rgit-cove, E01.6).
docs:
    COVE_DEV_UPDATE_DOCS=1 cargo test -p rgit-cove --test config_docs
