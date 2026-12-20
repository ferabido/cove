#!/usr/bin/env bash
# Smoke test of API clients against the built server (E09.5): the `tea` command line client and the
# Gitea Go SDK, both pinned below, run the operations the API implements. Plain git then clones the
# repository `tea` created. Needs go (for both clients) and git.
# Usage: scripts/api-smoke.sh [path/to/ferabido-cove]
set -euo pipefail

TEA_VERSION="${TEA_VERSION:-v0.9.2}"      # pinned; change on purpose
SDK_VERSION="${SDK_VERSION:-v0.20.0}"     # code.gitea.io/sdk/gitea, pinned
cd "$(dirname "$0")/.."
repo_root="$(pwd)"

bin="${1:-target/debug/ferabido-cove}"
if [ ! -x "$bin" ]; then
    cargo build -p ferabido-cove
fi

work="$(mktemp -d)"
server_pid=""
cleanup() {
    [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null && wait "$server_pid" 2>/dev/null || true
    chmod -R u+w "$work" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT

# The clients and their configuration live in the temporary directory, not in the home directory.
export HOME="$work/home"
export XDG_CONFIG_HOME="$work/home/.config"
export GOBIN="$work/bin"
export GOFLAGS="-mod=mod"
mkdir -p "$HOME" "$GOBIN"
export PATH="$GOBIN:$PATH"

go install "code.gitea.io/tea@$TEA_VERSION"

mkdir -p "$work/sdk"
cp scripts/api-sdk/main.go "$work/sdk/main.go"
(
    cd "$work/sdk"
    go mod init cove-api-sdk-smoke >/dev/null 2>&1
    go get "code.gitea.io/sdk/gitea@$SDK_VERSION" >/dev/null 2>&1
    go build -o "$GOBIN/api-sdk" .
)

port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
url="http://127.0.0.1:$port"

COVE_DATA_DIR="$work/data" \
COVE_HTTP_LISTEN="127.0.0.1:$port" \
COVE_BOOTSTRAP_ADMIN_NAME=admin \
COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org \
COVE_BOOTSTRAP_TOKEN_FILE="$work/token" \
    "$bin" >"$work/server.log" 2>&1 &
server_pid=$!

for _ in $(seq 1 100); do
    if [ -s "$work/token" ] && curl -fsS "$url/healthz" >/dev/null 2>&1; then
        break
    fi
    kill -0 "$server_pid" 2>/dev/null || { echo "the server exited:" >&2; cat "$work/server.log" >&2; exit 1; }
    sleep 0.2
done
[ -s "$work/token" ] || { echo "the server did not become ready:" >&2; cat "$work/server.log" >&2; exit 1; }
token="$(cat "$work/token")"

echo "== tea"
tea login add --name cove --url "$url" --token "$token"
tea repos create --login cove --name tea-smoke --private=false
tea repos list --login cove --output simple | tee "$work/repos.txt"
grep -q "tea-smoke" "$work/repos.txt" || { echo "tea does not list the repository it created" >&2; exit 1; }

echo "== tea issues and comments"
tea issues create --login cove --repo admin/tea-smoke --title "Something is wrong" --description "details"
tea comment --login cove --repo admin/tea-smoke 1 "I am on it"
tea issues list --login cove --repo admin/tea-smoke --output simple | tee "$work/issues.txt"
grep -q "Something is wrong" "$work/issues.txt" || { echo "tea does not list the issue it created" >&2; exit 1; }

echo "== git clone"
git clone -q "http://x-access-token:$token@127.0.0.1:$port/admin/tea-smoke.git" "$work/clone"

echo "== tea pull requests"
(
    cd "$work/clone"
    git config user.name smoke
    git config user.email smoke@example.org
    git switch -q -c main
    echo "main" > main.txt
    git add -A
    git commit -q -m "Start"
    git push -q origin main
    git switch -q -c topic
    echo "topic" > topic.txt
    git add -A
    git commit -q -m "Add a topic"
    git push -q origin topic
)
tea pulls create --login cove --repo admin/tea-smoke --head topic --base main --title "Add a topic"
tea pulls merge --login cove --repo admin/tea-smoke --style merge 2
(
    cd "$work/clone"
    git pull -q origin main
    [ -f topic.txt ] || { echo "the merged pull request is not on main" >&2; exit 1; }
)

echo "== Gitea Go SDK $SDK_VERSION"
api-sdk "$url" "$token"

echo "API client smoke tests passed"
