#!/usr/bin/env bash
# MCP conformance check with the MCP inspector's command line (E03.8).
#
# Starts the built `ferabido-cove` on a temporary data directory with a bootstrap administrator and token,
# then runs the inspector against `/mcp`: `tools/list` and a `tools/call` of a read tool (`list_users`).
# Fails on any error. Usage: scripts/mcp-conformance.sh [path/to/ferabido-cove]
# (default: target/debug/ferabido-cove, built with cargo when missing). Needs node/npx.
set -euo pipefail

INSPECTOR_VERSION="${INSPECTOR_VERSION:-2.19.0}" # pinned; change on purpose
cd "$(dirname "$0")/.."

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

# A free port.
port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
# The users toolset is not on by default (E03.5): the URL asks for it.
url="http://127.0.0.1:$port/mcp?toolsets=users"

COVE_DATA_DIR="$work/data" \
COVE_HTTP_LISTEN="127.0.0.1:$port" \
COVE_BOOTSTRAP_ADMIN_NAME=admin \
COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org \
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

inspect() {
    npx -y "@modelcontextprotocol/inspector@$INSPECTOR_VERSION" --cli "$url" \
        --transport http --header "Authorization: Bearer $(cat "$work/token")" "$@"
}

echo "== tools/list"
inspect --method tools/list >"$work/list.json"
python3 - "$work/list.json" <<'PY'
import json, sys
tools = json.load(open(sys.argv[1]))["tools"]
names = [t["name"] for t in tools]
assert "list_users" in names, names
print(f"{len(names)} tools listed")
PY

echo "== tools/call list_users"
inspect --method tools/call --tool-name list_users >"$work/call.json"
python3 - "$work/call.json" <<'PY'
import json, sys
result = json.load(open(sys.argv[1]))
assert not result.get("isError"), result
items = result["structuredContent"]["items"]
assert any(u["name"] == "admin" for u in items), items
print("list_users ok")
PY
echo "MCP conformance passed"
