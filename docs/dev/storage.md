# Object storage (E14.16)

Every file that is not source code or a database row lives in one content-addressed object store:
attachments (issues, comments, releases), package files and container blobs, Git LFS objects, and the
artifacts and caches of Actions (they are stored through the attachment blobs). The key is the lowercase
hexadecimal SHA-256 of the content. The interface is the `ObjectStore` trait of
`cove_core::attachments`: staging path, `put` (take a finished file), `open`, `delete`, `list_shard`
(the objects whose key starts with two hex digits), `purge_staging`, and the optional `presigned_url`.

## Back ends

| `storage.backend` | Where | Code |
|---|---|---|
| `local` (default) | `<data>/attachments/<2 hex>/<key>`, uploads staged in `<data>/attachments/tmp` | `LocalObjectStore` (cove-core) |
| `s3` | any S3-compatible bucket (AWS S3, MinIO, Ceph, Garage, ...) | `cove-s3`: `S3ObjectStore` |

`cove-s3` is a small client written for this: AWS Signature Version 4 with `ring` (HMAC) and `sha2`, HTTP
through `reqwest` with rustls. No AWS SDK, no program is started, no new licence (everything is MIT or
Apache-2.0). Its operations: PUT (single request, or multipart above 64 MiB in parts of 16 MiB), GET (a
stream, flat memory), HEAD, DELETE, a server-side copy onto itself (renews the modification time, see
below), ListObjectsV2 with continuation, and pre-signed GET URLs. The signing code is checked against the
examples of the AWS documentation (unit tests), the rest against a real server (below).

Settings (`docs/config.md`): `storage.backend`, `storage.s3_endpoint`, `s3_region`, `s3_bucket`,
`s3_prefix`, `s3_access_key`, `s3_secret_key` (prefer the environment, `COVE_STORAGE_S3_SECRET_KEY`, or
`s3_secret_key_file`; printed as `***`), `s3_path_style` (default true) and `s3_presign_downloads`.
The bucket must exist; the instance fails to start with a clear message when the settings are incomplete.

Semantics that differ from the local store:

- `put` of an object that exists renews its time with a copy of the object onto itself (`REPLACE`
  metadata directive), the counterpart of touching the file: the orphan cleanup only deletes objects
  older than one hour, so a concurrent second upload of the same content keeps it alive.
- Uploads are still staged on local disk first (the services hash while writing, then hand the finished
  file over). The staging directory is `<data>/attachments/tmp`; `purge_staging` cleans it up.
- `delete` reports whether the object existed (a HEAD first).
- Keys are `<prefix><2 hex>/<key>`; several instances can share a bucket with different prefixes.

## Pre-signed downloads

With `storage.s3_presign_downloads` an LFS download without a `Range` header is answered with `302` to a
pre-signed bucket URL valid for `lfs.token_ttl_secs`. The permission check is the same as for streaming
(`lfs::presigned_download`, after the repository access check), and only the holder of the URL can
download for its lifetime. Other downloads (attachments, packages) are not redirected yet: they pass
through the sandboxed user-content response and the package auth flows, which need the bytes to set
their headers.

## Moving data between back ends

```
ferabido-cove storage migrate --from local --to s3 [--dry-run] [--delete-source]
```

It lists the source shard by shard, skips objects that are in the destination with the same size,
streams the others through a staging file, **verifies the SHA-256 against the key** (an object that does
not match is reported as corrupt, not copied and never deleted from the source), and writes them. It does
not open the database. Procedure: configure the `storage.s3_*` settings, keep `storage.backend = local`,
run the command (the instance may keep running), switch `storage.backend` to `s3`, restart, run the
command once more for what was written meanwhile. The reverse direction is `--from s3 --to local`.

## Tests

`scripts/test-s3.sh` starts a MinIO container, runs the opt-in tests and removes the container. They
return at once when `COVE_TEST_S3_URL` is not set, so the normal suite needs no container:

- `crates/cove-s3/tests/minio.rs`: put/open/list/delete, renewing the time, multipart, pre-signed URLs
  (valid, tampered), wrong credentials, prefixes, staging purge.
- `crates/ferabido-cove/tests/storage_migrate.rs`: local to S3 and back, skipping, corrupt objects.
- `crates/cove-test/tests/lfs_http.rs`: a server on the S3 back end, an LFS object up and down, the redirect.

The `minio/minio` image is no longer published on Docker Hub; the script uses `chainguard/minio`
(override with `COVE_TEST_MINIO_IMAGE`).
