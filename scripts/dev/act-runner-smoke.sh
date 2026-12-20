#!/usr/bin/env bash
# Real-runner check of the Actions (E22.15): Gitea's unmodified runner (`act_runner`, since v6 named
# `gitea-runner`) against a throwaway ferabido-cove. A dev script, not part of the normal checks: it needs
# docker and network (the runner fetches actions/checkout, upload-artifact, download-artifact and cache from
# github.com and pulls the job image), and it starts processes.
#
# Usage: scripts/dev/act-runner-smoke.sh <gitea-runner binary> [ferabido-cove binary]
#   binary: https://gitea.com/gitea/runner/releases (linux-amd64, verify the published sha256)
#   ferabido-cove binary default: target/debug/ferabido-cove (built when missing)
# Environment: SMOKE_PORT (default 3301), SMOKE_IMAGE (job image), SMOKE_KEEP=1 keeps the work directory.
# The job containers use the host network, so the forge listens on all addresses and is reached as
# http://127.0.0.1:$SMOKE_PORT. Everything that was started is stopped at the end.
set -euo pipefail

cd "$(dirname "$0")/../.."
root="$PWD"
runner="$(realpath "${1:?usage: act-runner-smoke.sh <gitea-runner binary> [ferabido-cove binary]}")"
bin="${2:-target/debug/ferabido-cove}"
[ -x "$bin" ] || cargo build -p ferabido-cove
bin="$(realpath "$bin")"
port="${SMOKE_PORT:-3301}"
image="${SMOKE_IMAGE:-docker.gitea.com/runner-images:ubuntu-latest-slim}"
base="http://127.0.0.1:$port"
work="$(mktemp -d)"
server_pid=""
runner_pid=""
failures=0

cleanup() {
    [ -n "$runner_pid" ] && kill "$runner_pid" 2>/dev/null && wait "$runner_pid" 2>/dev/null || true
    [ -n "$server_pid" ] && kill "$server_pid" 2>/dev/null && wait "$server_pid" 2>/dev/null || true
    if [ "${SMOKE_KEEP:-}" = "1" ]; then echo "kept $work"; else rm -rf "$work"; fi
}
trap cleanup EXIT

ok() { echo "  ok    $*"; }
bad() { echo "  FAIL  $*"; failures=$((failures + 1)); }
check() { # check <description> <command...>
    local what="$1"
    shift
    if "$@" >/dev/null 2>&1; then ok "$what"; else bad "$what"; fi
}

echo "runner: $("$runner" --version)"
echo "work:   $work"

# --- the forge -----------------------------------------------------------------------------------------
echo 'smoke-test-pw-1' >"$work/pw"
COVE_DATA_DIR="$work/data" COVE_HTTP_LISTEN="0.0.0.0:$port" COVE_BASE_URL="$base" \
    COVE_SSH_LISTEN="127.0.0.1:$((port - 1000))" COVE_BOOTSTRAP_ADMIN_NAME=admin \
    COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE="$work/pw" \
    COVE_BOOTSTRAP_TOKEN_FILE="$work/admin.token" "$bin" serve >"$work/server.log" 2>&1 &
server_pid=$!
for _ in $(seq 1 100); do
    curl -fsS "$base/healthz" >/dev/null 2>&1 && break
    kill -0 "$server_pid" 2>/dev/null || { cat "$work/server.log"; exit 1; }
    sleep 0.2
done
token="$(cat "$work/admin.token")"
api() { # api <method> <path> [json]
    curl -sS -X "$1" -H "Authorization: token $token" -H 'content-type: application/json' \
        ${3:+-d "$3"} "$base/api/v1$2"
}
json() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }

# --- the runner ----------------------------------------------------------------------------------------
mkdir -p "$work/runner"
cd "$work/runner"
"$runner" config generate >config.yaml 2>/dev/null || "$runner" generate-config >config.yaml
sed -i 's|^  #network: ""|  network: "host"|' config.yaml
reg="$(api POST /admin/actions/runners/registration-token | json "d['token']")"
"$runner" register --no-interactive --instance "$base" --token "$reg" --name smoke \
    --labels "ubuntu-latest:docker://$image" -c config.yaml >register.log 2>&1 \
    && ok "runner registers (Ping and Register)" || { bad "runner registers"; cat register.log; exit 1; }
"$runner" daemon -c config.yaml >daemon.log 2>&1 &
runner_pid=$!
cd "$root"

# --- the repository ------------------------------------------------------------------------------------
api POST /user/repos '{"name":"demo"}' >/dev/null
api PUT /repos/admin/demo/actions/secrets/MY_SECRET '{"data":"s3cr3t-value-xyz"}' >/dev/null
api POST /repos/admin/demo/actions/variables/MY_VAR '{"value":"varvalue42"}' >/dev/null
repo="$work/repo"
mkdir -p "$repo/.gitea/workflows"
cd "$repo"
git init -q -b main .
export GIT_CONFIG_GLOBAL="$work/gitconfig" GIT_CONFIG_NOSYSTEM=1 HOME="$work"
git config user.name smoke
git config user.email smoke@example.org

cat >.gitea/workflows/ci.yml <<'EOF'
name: CI
on: [push, pull_request]
jobs:
  build:
    runs-on: ubuntu-latest
    strategy:
      matrix:
        v: [one, two]
    steps:
      - uses: actions/checkout@v4
      - run: |
          echo "sha=$(git rev-parse HEAD)"
          echo "server=$GITHUB_SERVER_URL api=$GITHUB_API_URL"
          echo "secret=${{ secrets.MY_SECRET }} var=${{ vars.MY_VAR }}"
      - run: mkdir -p out && echo "hello ${{ matrix.v }}" > out/file.txt
      - uses: actions/upload-artifact@v4
        with:
          name: art-${{ matrix.v }}
          path: out/
  collect:
    needs: build
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@v4
        with:
          pattern: art-*
          path: got
      - run: cat got/art-one/file.txt got/art-two/file.txt
EOF
cat >.gitea/workflows/cache.yml <<'EOF'
name: Cache
on: push
jobs:
  c:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/cache@v4
        with:
          path: cached
          key: smoke-${{ github.sha }}
          restore-keys: smoke-
      - run: mkdir -p cached && date > cached/stamp.txt
EOF
cat >.gitea/workflows/cache-forge.yml <<'EOF'
name: CacheForge
on: workflow_dispatch
jobs:
  c:
    runs-on: ubuntu-latest
    # The runner's own cache server is not the forge's; the forge's is reached by pointing the toolkit at it.
    env:
      ACTIONS_CACHE_URL: ${{ github.server_url }}/api/actions_pipeline/
    steps:
      - uses: actions/cache@v4
        with:
          path: cached
          key: forge-${{ github.run_number }}
          restore-keys: forge-
      - run: mkdir -p cached && date > cached/stamp.txt
EOF
cat >.gitea/workflows/dispatch.yml <<'EOF'
name: Dispatch
on:
  workflow_dispatch:
    inputs:
      who:
        required: true
        default: world
      mode:
        type: choice
        options: [fast, slow]
        default: fast
jobs:
  hi:
    runs-on: ubuntu-latest
    steps:
      - run: echo "hello ${{ inputs.who }} mode=${{ inputs.mode }} ev=${{ github.event.inputs.who }}"
EOF
cat >.gitea/workflows/fail.yml <<'EOF'
name: Fail
on: push
jobs:
  f:
    runs-on: ubuntu-latest
    steps:
      - run: echo before
      - run: exit 3
      - run: echo skipped-after-failure
      - if: always()
        run: echo cleanup-ran
EOF
cat >.gitea/workflows/v3.yml <<'EOF'
name: V3
on: workflow_dispatch
jobs:
  up:
    runs-on: ubuntu-latest
    steps:
      - run: |
          mkdir -p single multi/sub
          echo single-file > single/one.txt
          echo m1 > multi/a.txt
          echo m2 > multi/sub/b.txt
          head -c 3000000 /dev/zero > multi/big.bin
      - uses: actions/upload-artifact@v3
        with:
          name: v3-single
          path: single/one.txt
      - uses: actions/upload-artifact@v3
        with:
          name: v3-multi
          path: multi/
  down:
    needs: up
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@v3
        with:
          name: v3-single
          path: d1
      - uses: actions/download-artifact@v3
        with:
          name: v3-multi
          path: d2
      - run: |
          cat d1/one.txt d2/a.txt d2/sub/b.txt
          ls -l d2/big.bin | awk '{print "bigsize=" $5}'
EOF
cat >.gitea/workflows/reuse-called.yml <<'EOF'
name: Called
on:
  workflow_call:
    inputs:
      who:
        type: string
        required: true
      times:
        type: number
        default: 2
jobs:
  say:
    runs-on: ubuntu-latest
    steps:
      - run: echo "called who=${{ inputs.who }} times=${{ inputs.times }}"
EOF
cat >.gitea/workflows/reuse.yml <<'EOF'
name: Reuse
on: workflow_dispatch
jobs:
  call:
    uses: ./.gitea/workflows/reuse-called.yml
    with:
      who: Grace
      times: 3
EOF
cat >.gitea/workflows/long.yml <<'EOF'
name: Long
on: workflow_dispatch
jobs:
  l:
    runs-on: ubuntu-latest
    steps:
      - run: for i in $(seq 1 300); do echo tick $i; sleep 1; done
EOF
echo hi >README.md
git add -A
git commit -qm init
git remote add origin "http://admin:$token@127.0.0.1:$port/admin/demo.git"
git push -q origin main 2>/dev/null

# --- helpers on runs -----------------------------------------------------------------------------------
run_field() { # run_field <workflow name> <field> [nth, 0 = newest]
    api GET /repos/admin/demo/actions/tasks | json "[r for r in d['workflow_runs'] if r['name']=='$1'][${3:-0}]['$2']" 2>/dev/null
}
wait_run() { # wait_run <workflow name> <want status> [seconds]
    local end=$((SECONDS + ${3:-240})) now=""
    while [ $SECONDS -lt $end ]; do
        now="$(run_field "$1" status || true)"
        [ "$now" = "$2" ] && return 0
        sleep 3
    done
    echo "    $1 is '$now', wanted '$2'"
    return 1
}
job_log() { api GET "/repos/admin/demo/actions/jobs/$1/logs"; }
cat >"$work/mcp.py" <<'EOF'
import json, sys, urllib.request
base, token, tool, args = sys.argv[1:5]
url = base + '/mcp?toolsets=actions'
def post(body, sid=None):
    h = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json',
         'Accept': 'application/json, text/event-stream'}
    if sid:
        h['Mcp-Session-Id'] = sid
    r = urllib.request.urlopen(urllib.request.Request(url, json.dumps(body).encode(), h))
    return r.headers.get('Mcp-Session-Id'), r.read().decode()
sid, _ = post({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
    "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "smoke", "version": "1"}}})
post({"jsonrpc": "2.0", "method": "notifications/initialized"}, sid)
print(post({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": tool, "arguments": json.loads(args)}}, sid)[1])
EOF
mcp() { python3 "$work/mcp.py" "$base" "$token" "$1" "$2"; }
job_ids() {
    local run
    run="$(run_field "$1" id)"
    mcp get_workflow_run "{\"repository\":{\"owner\":\"admin\",\"name\":\"demo\"},\"run\":$run}" | python3 -c "
import sys, json
t = sys.stdin.read()
d = json.JSONDecoder().raw_decode(t[t.index('structuredContent') + len('structuredContent\":'):])[0]
print(' '.join(str(j['id']) for j in d['jobs']))"
}
logs_of() { for j in $(job_ids "$1"); do job_log "$j"; done; }

echo "== push: checkout, matrix with needs, secret and variable, artifacts v4, cache, failing step"
wait_run CI success && ok "CI run (checkout with the job token, 2-cell matrix, needs, artifacts) succeeds" ||
    { bad "CI run succeeds"; logs_of CI | tail -40; }
ci_log="$(logs_of CI)"
check "checkout fetched the commit" grep -q "sha=$(git rev-parse HEAD)" <<<"$ci_log"
check "GITHUB_SERVER_URL is the forge" grep -q "server=$base " <<<"$ci_log"
check "the variable is shown" grep -q "var=varvalue42" <<<"$ci_log"
check "the secret is masked" grep -q "secret=\*\*\* " <<<"$ci_log"
check "the secret is not in the log" bash -c '! grep -q s3cr3t-value-xyz <<<"$1"' _ "$ci_log"
check "the artifacts of both cells arrive" grep -q "hello two" <<<"$ci_log"
wait_run Cache success && ok "cache workflow (runner's own cache server) succeeds" || bad "cache workflow succeeds"
wait_run Fail failure && ok "the failing run fails" || bad "the failing run fails"
fail_log="$(logs_of Fail)"
check "a step after the failing one is skipped" bash -c '! grep -q "^skipped-after-failure" <<<"$1"' _ "$fail_log"
check "if: always() runs after the failure" grep -q "^cleanup-ran" <<<"$fail_log"

echo "== commit status"
statuses="$(api GET /repos/admin/demo/commits/main/statuses | json "' '.join(s['context']+'='+s['status'] for s in d)")"
check "status of a matrix cell" grep -q "CI / build (one) (push)=success" <<<"$statuses"
check "status of the failed job" grep -q "Fail / f (push)=failure" <<<"$statuses"

echo "== workflow_dispatch with inputs, forge cache service"
api POST /repos/admin/demo/actions/workflows/dispatch.yml/dispatches '{"ref":"main","inputs":{"who":"Ada","mode":"slow"}}' >/dev/null
wait_run Dispatch success && ok "dispatch run succeeds" || bad "dispatch run succeeds"
check "inputs reach the job" grep -q "hello Ada mode=slow ev=Ada" <<<"$(logs_of Dispatch)"
for _ in 1 2; do
    api POST /repos/admin/demo/actions/workflows/cache-forge.yml/dispatches '{"ref":"main"}' >/dev/null
    wait_run CacheForge success || bad "forge cache run succeeds"
    sleep 4
done
check "forge cache: second run restores the first run's entry" grep -q "Cache restored from key: forge-" <<<"$(logs_of CacheForge)"

echo "== artifacts v3 and a reusable workflow"
api POST /repos/admin/demo/actions/workflows/v3.yml/dispatches '{"ref":"main"}' >/dev/null
wait_run V3 success && ok "upload/download-artifact@v3 (single file, directory with a 3 MB file) succeed" ||
    { bad "artifact v3 run succeeds"; logs_of V3 | tail -30; }
v3_log="$(logs_of V3)"
check "v3: the single file arrives" grep -q "^single-file" <<<"$v3_log"
check "v3: the directory arrives with its sub directory" grep -q "^m2" <<<"$v3_log"
check "v3: the big file keeps its size" grep -q "bigsize=3000000" <<<"$v3_log"
api POST /repos/admin/demo/actions/workflows/reuse.yml/dispatches '{"ref":"main"}' >/dev/null
wait_run Reuse success && ok "reusable workflow with inputs succeeds" || { bad "reusable workflow succeeds"; logs_of Reuse | tail -20; }
check "the inputs reach the called workflow" grep -q "called who=Grace times=3" <<<"$(logs_of Reuse)"

echo "== pull request"
git checkout -qb feature
echo x >feat.txt
git add -A
git commit -qm feature
git push -q origin feature 2>/dev/null
api POST /repos/admin/demo/pulls '{"title":"Feat","head":"feature","base":"main"}' >/dev/null
sleep 5
check "the pull request starts a run" bash -c "$(declare -f api run_field json); token='$token'; base='$base'; api GET /repos/admin/demo/actions/tasks | grep -q pull_request"
for _ in $(seq 1 60); do
    s="$(api GET /repos/admin/demo/commits/feature/statuses | json "' '.join(s['context']+'='+s['status'] for s in d)" || true)"
    grep -q "collect (pull_request)=success" <<<"$s" && break
    sleep 3
done
check "pull request statuses are on its head" grep -q "CI / collect (pull_request)=success" <<<"$s"

echo "== live log, cancel, rerun"
api POST /repos/admin/demo/actions/workflows/long.yml/dispatches '{"ref":"main"}' >/dev/null
wait_run Long running 120 && ok "the long run starts" || bad "the long run starts"
long_run="$(run_field Long id)"
long_job="$(job_ids Long | cut -d' ' -f1)"
sleep 8
check "the log is readable while the job runs" grep -q "^tick 3" <<<"$(job_log "$long_job")"
check "the cancel is accepted" mcp cancel_workflow_run "{\"repository\":{\"owner\":\"admin\",\"name\":\"demo\"},\"run\":$long_run}"
wait_run Long cancelled 60 && ok "the run is cancelled and the runner stops the job" || bad "the run is cancelled"
for _ in $(seq 1 20); do
    grep -q "^Job cancelled" <<<"$(job_log "$long_job")" && break
    sleep 2
done
check "the runner stopped the job and reported the cancel" grep -q "^Job cancelled" <<<"$(job_log "$long_job")"
ci_run="$(run_field CI id 1)"
check "the rerun is accepted" mcp rerun_workflow_run "{\"repository\":{\"owner\":\"admin\",\"name\":\"demo\"},\"run\":$ci_run}"
sleep 5
wait_run CI success 240 && ok "the rerun succeeds (artifacts of the first attempt replaced)" || bad "the rerun succeeds"

echo
if [ "$failures" -eq 0 ]; then echo "all checks passed"; else echo "$failures check(s) failed (SMOKE_KEEP=1 keeps the logs)"; exit 1; fi
