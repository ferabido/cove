#!/usr/bin/env bash
# Runs the opt-in PostgreSQL tests against a throw-away postgres:17 container (E14.15,
# docs/dev/postgres.md). Needs Docker. The container is removed at the end, also on failure.
# With COVE_TEST_POSTGRES_URL already set that server is used and no container is started.
set -eu
cd "$(dirname "$0")/.."

name="cove-test-pg-$$"
if [ -z "${COVE_TEST_POSTGRES_URL:-}" ]; then
  image=${COVE_TEST_POSTGRES_IMAGE:-postgres:17}
  port=${COVE_TEST_POSTGRES_PORT:-15432}
  trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
  docker run -d --name "$name" -p "127.0.0.1:$port:5432" \
    -e POSTGRES_USER=cove -e POSTGRES_PASSWORD=covetest -e POSTGRES_DB=cove "$image" >/dev/null
  for _ in $(seq 1 60); do
    docker exec "$name" pg_isready -U cove -d cove >/dev/null 2>&1 && break
    sleep 0.5
  done
  # The first start of the image restarts the server once after initialising: wait for the second one.
  sleep 2
  for _ in $(seq 1 60); do
    docker exec "$name" pg_isready -U cove -d cove >/dev/null 2>&1 && break
    sleep 0.5
  done
  export COVE_TEST_POSTGRES_URL="postgres://cove:covetest@127.0.0.1:$port/cove"
fi

cargo test -p cove-store --features postgres -j 4 -- --test-threads=4
cargo test -p cove-test --features postgres -j 4 --test postgres_copy -- --test-threads=4
