#!/usr/bin/env bash
# MCP OAuth check with a headless client (E03.18).
#
# Starts the built `ferabido-cove` on a temporary data directory with a bootstrap administrator who has a
# password, then runs scripts/mcp-oauth-client.mjs against it: the TypeScript SDK's OAuth client (discovery,
# dynamic client registration, PKCE, resource indicator, token exchange) with a scripted browser that signs
# in and consents on the instance's real pages; then tools/list, a tools/call and the revocation of the
# grant. Nothing in the server is special for the check: there is no test-only consent. Fails on any error.
# Usage: scripts/mcp-oauth-check.sh [path/to/ferabido-cove]
# (default: target/debug/ferabido-cove, built with cargo when missing). Needs node/npm and network access to
# the npm registry (once, for the pinned SDK).
set -euo pipefail

SDK_VERSION="${SDK_VERSION:-1.32.2}" # @modelcontextprotocol/sdk, pinned; change on purpose
cd "$(dirname "$0")/.."
root="$PWD"

bin="${1:-target/debug/ferabido-cove}"
if [ ! -x "$bin" ]; then
    cargo build -p ferabido-cove
fi

work="$(mktemp -d)"
server_pid=""
cleanup() {
    [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null && wait "$server_pid" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

# The client and its pinned SDK live in their own directory, apart from the repository.
mkdir "$work/client"
cp "$root/scripts/mcp-oauth-client.mjs" "$work/client/check.mjs"
(
    cd "$work/client"
    printf '{"private":true,"type":"module"}\n' >package.json
    npm install --no-audit --no-fund --silent "@modelcontextprotocol/sdk@$SDK_VERSION"
)

port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
password="Check-$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
(umask 077 && printf '%s\n' "$password" >"$work/password")

COVE_DATA_DIR="$work/data" \
COVE_HTTP_LISTEN="127.0.0.1:$port" \
COVE_BOOTSTRAP_ADMIN_NAME=admin \
COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org \
COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE="$work/password" \
COVE_BOOTSTRAP_TOKEN_FILE="$work/token" \
    "$bin" >"$work/server.log" 2>&1 &
server_pid=$!

for _ in $(seq 1 100); do
    if [ -s "$work/token" ] && curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null 2>&1; then
        break
    fi
    kill -0 "$server_pid" 2>/dev/null || { echo "the server exited:" >&2; cat "$work/server.log" >&2; exit 1; }
    sleep 0.2
done
[ -s "$work/token" ] || { echo "the server did not become ready:" >&2; cat "$work/server.log" >&2; exit 1; }

if ! (
    cd "$work/client"
    COVE_URL="http://127.0.0.1:$port" COVE_LOGIN=admin COVE_PASSWORD="$password" node check.mjs
); then
    echo "the server log:" >&2
    cat "$work/server.log" >&2
    exit 1
fi
