#!/usr/bin/env bash
# Runs the test suite against PostgreSQL (E14.15, docs/dev/postgres.md). The services are built for
# PostgreSQL with the cargo feature `cove-store/pg-store`; every test that opens a store creates its own
# schema (prefix COVE_TEST_POSTGRES_SCHEMA_PREFIX, default cove_test_) in the database at
# COVE_TEST_POSTGRES_URL, and this script drops the schemas at the end.
#
#   scripts/test-postgres.sh                 # all crates, one cargo call per crate
#   scripts/test-postgres.sh cove-core       # one crate (further arguments go to the test binaries)
#   scripts/test-postgres.sh cove-core -- some_test
#
# With COVE_TEST_POSTGRES_URL set that server is used; otherwise a throw-away postgres:17 container is
# started (needs Docker) and removed at the end, also on failure. SQLite-only tests are compiled out
# under the feature. Tests that start the server binary or need git are as in the normal suite.
set -u
cd "$(dirname "$0")/.."
export COVE_SSH_LISTEN="${COVE_SSH_LISTEN:-127.0.0.1:0}"
export COVE_TEST_POSTGRES_SCHEMA_PREFIX="${COVE_TEST_POSTGRES_SCHEMA_PREFIX:-cove_test_}"

name="cove-test-pg-$$"
cleanup() {
  if [ -n "${started:-}" ]; then
    docker rm -f "$name" >/dev/null 2>&1 || true
  elif command -v psql >/dev/null 2>&1; then
    psql "$COVE_TEST_POSTGRES_URL" -Atq -c "SELECT format('DROP SCHEMA %I CASCADE', nspname) FROM pg_namespace WHERE nspname LIKE '${COVE_TEST_POSTGRES_SCHEMA_PREFIX}%'" \
      | psql "$COVE_TEST_POSTGRES_URL" -q >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT
if [ -z "${COVE_TEST_POSTGRES_URL:-}" ]; then
  image=${COVE_TEST_POSTGRES_IMAGE:-postgres:17}
  port=${COVE_TEST_POSTGRES_PORT:-15432}
  docker run -d --name "$name" -p "127.0.0.1:$port:5432" \
    -e POSTGRES_USER=cove -e POSTGRES_PASSWORD=covetest -e POSTGRES_DB=cove "$image" >/dev/null
  started=1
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

# The crates that open a store, in dependency order. cove-store also runs the dialect tests of the
# `postgres` feature in its own (SQLite) build: scripts/test-postgres.sh --dialect.
if [ "${1:-}" = "--dialect" ]; then
  cargo test -p cove-store --features postgres -j 4 -- --test-threads=4 || exit 1
  cargo test -p cove-test --features postgres -j 4 --test postgres_copy -- --test-threads=4
  exit $?
fi
crates=(cove-store cove-core cove-jobs cove-mail cove-auth-web cove-api cove-mcp cove-transport cove-web ferabido-cove cove-test)
extra=()
if [ $# -gt 0 ]; then
  crates=("$1")
  shift
  [ "${1:-}" = "--" ] && shift
  extra=("$@")
fi
failed=()
for crate in "${crates[@]}"; do
  echo "=== $crate (PostgreSQL) ==="
  # `-p cove-store` too: the feature is named through it (crates that do not depend on cove-store directly
  # cannot name it). Its tests only run for the first crate.
  select=(-p "$crate")
  [ "$crate" = cove-store ] || select+=(-p cove-store)
  cargo test --no-fail-fast "${select[@]}" --features cove-store/pg-store -j 4 -- --test-threads=4 "${extra[@]}" || failed+=("$crate")
done
if [ ${#failed[@]} -gt 0 ]; then
  echo "FAILED on PostgreSQL: ${failed[*]}" >&2
  exit 1
fi
echo "all crates pass on PostgreSQL"
