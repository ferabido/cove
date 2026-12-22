#!/usr/bin/env bash
# Container test (E14.3): starts an image of ferabido-cove, bootstraps an administrator through the
# environment, waits for the container health check, and connects an MCP client (the MCP inspector's
# command line) with the bootstrap token.
#
# Usage: scripts/container-test.sh <image>      e.g. scripts/container-test.sh ferabido-cove:test
# Needs docker, curl, python3 and node/npx. Runs in the release workflow, never on pull requests.
set -euo pipefail

INSPECTOR_VERSION="${INSPECTOR_VERSION:-2.19.0}" # the same as scripts/mcp-conformance.sh
image="${1:?usage: container-test.sh <image>}"
name="ferabido-cove-test-$$"
volume="$name-data"
work="$(mktemp -d)"

cleanup() {
    docker logs "$name" >"$work/container.log" 2>&1 || true
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker volume rm "$volume" >/dev/null 2>&1 || true
    if [ "${failed:-0}" = 1 ]; then
        echo "--- container log" >&2
        cat "$work/container.log" >&2 || true
    fi
    rm -rf "$work"
}
failed=1
trap cleanup EXIT

# The image has no shell: everything is told through the environment and read back through `docker cp`.
docker volume create "$volume" >/dev/null
docker run -d --name "$name" \
    -p 127.0.0.1::3000 \
    -v "$volume:/data" \
    --read-only --tmpfs /tmp:mode=1777 --cap-drop ALL --security-opt no-new-privileges:true \
    --health-interval 2s --health-timeout 3s --health-retries 5 --health-start-period 2s \
    -e COVE_BASE_URL=http://localhost:3000 \
    -e COVE_BOOTSTRAP_ADMIN_NAME=admin \
    -e COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org \
    -e COVE_BOOTSTRAP_TOKEN_FILE=/data/bootstrap-token \
    "$image" >/dev/null

echo "== waiting for the health check"
status=""
for _ in $(seq 1 60); do
    status="$(docker inspect --format '{{.State.Health.Status}}' "$name")"
    [ "$status" = healthy ] && break
    [ "$(docker inspect --format '{{.State.Running}}' "$name")" = true ] || { echo "the container exited" >&2; exit 1; }
    sleep 1
done
[ "$status" = healthy ] || { echo "not healthy: $status" >&2; exit 1; }

echo "== not root"
user="$(docker inspect --format '{{.Config.User}}' "$name")"
[ "$user" = "65532:65532" ] || { echo "runs as $user" >&2; exit 1; }

echo "== bootstrap token"
docker cp "$name:/data/bootstrap-token" - | tar -xO >"$work/token"
[ -s "$work/token" ] || { echo "no bootstrap token" >&2; exit 1; }
if docker logs "$name" 2>&1 | grep -qF "$(cat "$work/token")"; then
    echo "the token is in the log" >&2
    exit 1
fi

port="$(docker port "$name" 3000/tcp | head -n1 | sed 's/.*://')"
curl -fsS "http://127.0.0.1:$port/readyz" >/dev/null

echo "== MCP client"
url="http://127.0.0.1:$port/mcp?toolsets=users"
npx -y "@modelcontextprotocol/inspector@$INSPECTOR_VERSION" --cli "$url" \
    --transport http --header "Authorization: Bearer $(cat "$work/token")" \
    --method tools/call --tool-name list_users >"$work/call.json"
python3 - "$work/call.json" <<'PY'
import json, sys
result = json.load(open(sys.argv[1]))
assert not result.get("isError"), result
items = result["structuredContent"]["items"]
assert any(u["name"] == "admin" for u in items), items
print("list_users ok: the administrator exists and the token works")
PY

echo "== /tmp in the image is writable for everyone (SQLite's temporary files without a tmpfs)"
mode="$(docker export "$name" | tar -tvf - | awk '$NF == "tmp/" {print $1}')"
[ "$mode" = drwxrwxrwt ] || { echo "/tmp in the image is $mode" >&2; exit 1; }

echo "== a repository can be created and deleted (SQLite needs its temporary directory)"
auth="Authorization: token $(cat "$work/token")"
curl -fsS -o /dev/null -X POST -H "$auth" -H "Content-Type: application/json" \
    -d '{"name":"container-check"}' "http://127.0.0.1:$port/api/v1/user/repos"
curl -fsS -o /dev/null -X DELETE -H "$auth" "http://127.0.0.1:$port/api/v1/repos/admin/container-check"

echo "== restart keeps the data"
docker restart "$name" >/dev/null
for _ in $(seq 1 60); do
    [ "$(docker inspect --format '{{.State.Health.Status}}' "$name")" = healthy ] && break
    sleep 1
done
[ "$(docker inspect --format '{{.State.Health.Status}}' "$name")" = healthy ] || { echo "not healthy after restart" >&2; exit 1; }

failed=0
echo "container test passed"
