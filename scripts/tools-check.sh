#!/usr/bin/env bash
# Tool integrations check (E09.17): which of the clients ferabido-cove is meant to work with are installed on
# this machine, and, where a pinned client can run without network, run it. Nothing here needs the network
# unless you pass --with-network (it then runs scripts/api-smoke.sh, which installs tea and the Gitea Go SDK
# at their pinned versions). The tests in crates/cove-api/tests/clients.rs replay the call sequences of tea,
# Renovate and IDE plugins without any of them installed.
# Usage: scripts/tools-check.sh [--with-network] [path/to/ferabido-cove]
set -uo pipefail
cd "$(dirname "$0")/.."

network=0
if [ "${1:-}" = "--with-network" ]; then network=1; shift; fi
bin="${1:-target/debug/ferabido-cove}"

version_of() {
    # $1 = command, rest = version arguments; prints the first line or "not installed".
    local cmd="$1"; shift
    if command -v "$cmd" >/dev/null 2>&1; then
        "$cmd" "$@" 2>&1 | head -n 1
    else
        echo "not installed"
    fi
}

printf '%-12s %s\n' "tool" "version on this machine"
printf '%-12s %s\n' "tea" "$(version_of tea --version)"
printf '%-12s %s\n' "go (SDK)" "$(version_of go version)"
printf '%-12s %s\n' "node (JS)" "$(version_of node --version)"
printf '%-12s %s\n' "renovate" "$(version_of renovate --version)"
printf '%-12s %s\n' "terraform" "$(version_of terraform version)"
printf '%-12s %s\n' "git" "$(version_of git --version)"
echo
echo "Replays (no network, no tools needed):"
cargo test -p cove-api -j 4 --test clients -- --test-threads=4 2>&1 | grep -E "^test |test result" || exit 1
cargo test -p cove-api -j 4 --test woodpecker -- --test-threads=4 2>&1 | grep -E "^test |test result" || exit 1

if [ "$network" = 1 ]; then
    echo
    echo "Pinned clients against a local server (needs the network to fetch them):"
    scripts/api-smoke.sh "$bin"
else
    echo
    echo "Skipped scripts/api-smoke.sh (tea and the Gitea Go SDK; use --with-network)."
fi
