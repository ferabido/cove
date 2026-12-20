#!/usr/bin/env bash
# Woodpecker end-to-end (E12.5): an unmodified Woodpecker server and agent (containers, versions pinned
# below) against the built `ferabido-cove`: OAuth2 sign-in with ferabido-cove as the provider, repository
# activation (the hook), a git push that starts a pipeline through the webhook, and the commit status the
# pipeline reports back. Needs docker (the images are pulled once), python3 and git.
# Usage: scripts/woodpecker-e2e.sh [path/to/ferabido-cove]
# The containers use the host network, so ferabido-cove, Woodpecker and the agent reach each other on
# 127.0.0.1. The pipeline sets `skip_clone` (its step containers sit on docker's bridge network and could
# not reach 127.0.0.1), so what is checked is the forge side: login, hook, webhook, status.
set -euo pipefail

WOODPECKER_VERSION="${WOODPECKER_VERSION:-v3.21.0}" # woodpeckerci/woodpecker-server and -agent, pinned; change on purpose
cd "$(dirname "$0")/.."
root="$PWD"

bin="${1:-target/debug/ferabido-cove}"
if [ ! -x "$bin" ]; then
    cargo build -p ferabido-cove
fi

work="$(mktemp -d)"
suffix="$$"
server_pid=""
cleanup() {
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "---- ferabido-cove log" >&2
        tail -n 60 "$work/server.log" >&2 || true
        for name in "wp-server-$suffix" "wp-agent-$suffix"; do
            echo "---- $name log" >&2
            docker logs --tail 80 "$name" >&2 || true
        done
    fi
    docker rm -f "wp-server-$suffix" "wp-agent-$suffix" >/dev/null 2>&1 || true
    [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null && wait "$server_pid" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

free_port() {
    python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])'
}
cove_port="$(free_port)"
wp_port="$(free_port)"
grpc_port="$(free_port)"
cove="http://127.0.0.1:$cove_port"
wp="http://127.0.0.1:$wp_port"
password="Check-$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')"
(umask 077 && printf '%s\n' "$password" >"$work/password")

# ferabido-cove refuses webhook targets on internal addresses unless the setting allows them.
COVE_DATA_DIR="$work/data" \
COVE_HTTP_LISTEN="127.0.0.1:$cove_port" \
COVE_SSH_LISTEN="${COVE_SSH_LISTEN:-127.0.0.1:0}" \
COVE_WEBHOOKS_ALLOWED_HOSTS="127.0.0.1,localhost" \
COVE_BOOTSTRAP_ADMIN_NAME=admin \
COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org \
COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE="$work/password" \
COVE_BOOTSTRAP_TOKEN_FILE="$work/token" \
    "$bin" >"$work/server.log" 2>&1 &
server_pid=$!
for _ in $(seq 1 100); do
    if [ -s "$work/token" ] && curl -fsS "$cove/healthz" >/dev/null 2>&1; then
        break
    fi
    kill -0 "$server_pid" 2>/dev/null || { echo "ferabido-cove exited" >&2; exit 1; }
    sleep 0.2
done
[ -s "$work/token" ] || { echo "ferabido-cove did not become ready" >&2; exit 1; }
token="$(cat "$work/token")"

json_field() { python3 -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }
cove_api() { # method path [json]
    curl -fsS -X "$1" -H "Authorization: token $token" -H "Content-Type: application/json" \
        ${3:+-d "$3"} "$cove/api/v1$2"
}

echo "== the OAuth2 application and the repository"
app="$(cove_api POST /user/applications/oauth2 \
    "{\"name\":\"Woodpecker\",\"confidential_client\":true,\"redirect_uris\":[\"$wp/authorize\"]}")"
client_id="$(printf '%s' "$app" | json_field client_id)"
client_secret="$(printf '%s' "$app" | json_field client_secret)"
cove_api POST /user/repos '{"name":"ci","private":false}' >/dev/null
git init -q -b main "$work/clone"
(
    cd "$work/clone"
    git config user.name smoke
    git config user.email smoke@example.org
    printf 'skip_clone: true\nsteps:\n  - name: hello\n    image: alpine:3.20\n    commands:\n      - echo hello from ferabido-cove\n' >.woodpecker.yaml
    git add -A
    git commit -q -m "Add a pipeline"
    git remote add origin "http://x-access-token:$token@127.0.0.1:$cove_port/admin/ci.git"
    git push -q origin main
)

echo "== Woodpecker $WOODPECKER_VERSION"
agent_secret="$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')"
docker run -d --name "wp-server-$suffix" --network host \
    -e WOODPECKER_HOST="$wp" \
    -e WOODPECKER_SERVER_ADDR=":$wp_port" \
    -e WOODPECKER_GRPC_ADDR=":$grpc_port" \
    -e WOODPECKER_OPEN=true \
    -e WOODPECKER_ADMIN=admin \
    -e WOODPECKER_AGENT_SECRET="$agent_secret" \
    -e WOODPECKER_GITEA=true \
    -e WOODPECKER_GITEA_URL="$cove" \
    -e WOODPECKER_GITEA_CLIENT="$client_id" \
    -e WOODPECKER_GITEA_SECRET="$client_secret" \
    -e WOODPECKER_LOG_LEVEL=debug \
    "woodpeckerci/woodpecker-server:$WOODPECKER_VERSION" >/dev/null
docker run -d --name "wp-agent-$suffix" --network host \
    -e WOODPECKER_SERVER="127.0.0.1:$grpc_port" \
    -e WOODPECKER_AGENT_SECRET="$agent_secret" \
    -e WOODPECKER_MAX_WORKFLOWS=1 \
    -v /var/run/docker.sock:/var/run/docker.sock \
    "woodpeckerci/woodpecker-agent:$WOODPECKER_VERSION" >/dev/null
for _ in $(seq 1 60); do
    curl -fsS "$wp/healthz" >/dev/null 2>&1 && break
    sleep 1
done
curl -fsS "$wp/healthz" >/dev/null || { echo "Woodpecker did not become ready" >&2; exit 1; }

COVE_URL="$cove" COVE_LOGIN=admin COVE_PASSWORD="$password" COVE_TOKEN="$token" \
WP_URL="$wp" REPO=admin/ci CLONE_DIR="$work/clone" \
    python3 "$root/scripts/woodpecker-e2e.py"
