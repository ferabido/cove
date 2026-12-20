#!/usr/bin/env bash
# Runs the opt-in S3 tests against a throw-away MinIO container (E14.16, docs/dev/storage.md).
#
# Needs Docker. Image: $COVE_TEST_MINIO_IMAGE (default chainguard/minio, a MinIO build; the
# minio/minio image is no longer published on Docker Hub). The container is removed at the end, also on
# failure. With COVE_TEST_S3_URL already set the container is skipped and that server is used.
set -eu
cd "$(dirname "$0")/.."

name="cove-test-minio-$$"
if [ -z "${COVE_TEST_S3_URL:-}" ]; then
  image=${COVE_TEST_MINIO_IMAGE:-chainguard/minio:latest}
  port=${COVE_TEST_MINIO_PORT:-19000}
  trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
  docker run -d --name "$name" -p "127.0.0.1:$port:9000" \
    -e MINIO_ROOT_USER=covetest -e MINIO_ROOT_PASSWORD=covetest-secret \
    "$image" server /data >/dev/null
  for _ in $(seq 1 60); do
    curl -fs "http://127.0.0.1:$port/minio/health/live" >/dev/null 2>&1 && break
    sleep 0.5
  done
  export COVE_TEST_S3_URL="http://127.0.0.1:$port"
fi
export COVE_TEST_S3_ACCESS_KEY=${COVE_TEST_S3_ACCESS_KEY:-covetest}
export COVE_TEST_S3_SECRET_KEY=${COVE_TEST_S3_SECRET_KEY:-covetest-secret}

cargo test -p cove-s3 -j 4 -- --test-threads=4
cargo test -p ferabido-cove -j 4 --test storage_migrate -- --test-threads=4
cargo test -p cove-test -j 4 --test lfs_http -- --test-threads=4 objects_live_in_the_bucket
