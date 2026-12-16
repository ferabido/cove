#!/usr/bin/env bash
# Prepares the reference repositories of the budget tests (docs/dev/budgets.md): small, medium and large
# (100,000 commits, 50,000 files). Deterministic and cached by a version stamp: a repeated run does nothing.
#
#   scripts/reference-repos.sh [small|medium|large|all]... [--dir <directory>]
#
# Default: small and medium, in $COVE_TEST_REFERENCE_DIR or target/reference-repos. Needs the git client (only as
# the client that imports the generated stream; the server never starts it).
set -euo pipefail
cd "$(dirname "$0")/.."
exec cargo run -q -j 4 -p cove-test --bin reference-repos -- "$@"
