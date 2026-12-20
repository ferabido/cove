#!/usr/bin/env bash
# End-to-end smoke suite (E24.7): Playwright against the built `ferabido-cove`.
#
# Starts the server on a temporary data directory and a free port, reads the one-time setup token from the
# start banner, installs the dependencies of `e2e/` (versions pinned in e2e/package.json and its lockfile)
# and runs the suite in Chromium. CI only by design; it works locally when node/npx are available.
# Usage: scripts/e2e.sh [path/to/ferabido-cove]  (default: target/debug/ferabido-cove, built when missing)
# Failure artifacts (screenshots, traces) stay in e2e/test-results. PLAYWRIGHT_BROWSERS_PATH selects the
# browser cache (default ~/.cache/ms-playwright); E2E_INSTALL_DEPS=1 adds `--with-deps` (CI).
set -euo pipefail

cd "$(dirname "$0")/.."
root="$PWD"
bin="${1:-target/debug/ferabido-cove}"
if [ ! -x "$bin" ]; then
    cargo build -p ferabido-cove
fi
bin="$(realpath "$bin")"

work="$(mktemp -d)"
server_pid=""
cleanup() {
    [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null && wait "$server_pid" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
# `localhost`, not the address: WebAuthn needs a domain name as the relying party id (the passkey tests).
base="http://localhost:$port"

# One browser signs in many times in a row from one address: the limiter stays on, with room for the suite.
COVE_DATA_DIR="$work/data" COVE_HTTP_LISTEN="127.0.0.1:$port" COVE_BASE_URL="$base" \
    COVE_RATE_LIMIT_AUTH_BURST=1000 COVE_RATE_LIMIT_AUTH_PER_MINUTE=1000 \
    COVE_RATE_LIMIT_SIGN_IN_ADDRESS_FREE_ATTEMPTS=1000 \
    "$bin" >"$work/server.log" 2>&1 &
server_pid=$!

token=""
for _ in $(seq 1 150); do
    token="$(sed -n 's/.*setup .*token: \([^ ]*\).*/\1/p' "$work/server.log" | head -n 1)"
    if [ -n "$token" ] && curl -fsS "$base/healthz" >/dev/null 2>&1; then
        break
    fi
    kill -0 "$server_pid" 2>/dev/null || { echo "the server exited:" >&2; cat "$work/server.log" >&2; exit 1; }
    sleep 0.2
done
[ -n "$token" ] || { echo "no setup token in the server banner:" >&2; cat "$work/server.log" >&2; exit 1; }

cd "$root/e2e"
npm ci --no-audit --no-fund
if [ "${E2E_INSTALL_DEPS:-}" = "1" ]; then
    npx playwright install --with-deps chromium
else
    npx playwright install chromium
fi
E2E_BASE_URL="$base" E2E_SETUP_TOKEN="$token" npx playwright test "${@:2}"
