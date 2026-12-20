# Container

The image is built from scratch around the static binary: no shell, no package manager, runs as user
65532, everything it owns is in the volume `/data`. Images exist for linux/amd64 and linux/arm64
(`ghcr.io/flomaetschke/ferabido-cove`).

```sh
docker run -d --name ferabido-cove -p 3000:3000 -p 2222:2222 -v ferabido-cove-data:/data \
  -e COVE_BASE_URL=http://localhost:3000 \
  -e COVE_BOOTSTRAP_ADMIN_NAME=admin -e COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org \
  -e COVE_BOOTSTRAP_TOKEN_FILE=/data/bootstrap-token \
  ghcr.io/flomaetschke/ferabido-cove:0.1
docker cp ferabido-cove:/data/bootstrap-token - | tar -xO     # the token for your MCP client
```

A complete example with hardening options: [docker/compose.example.yaml](../../docker/compose.example.yaml).

| Variable | Meaning |
|---|---|
| `COVE_DATA_DIR` | `/data` in the image |
| `COVE_HTTP_LISTEN`, `COVE_SSH_LISTEN` | `0.0.0.0:3000`, `0.0.0.0:2222` in the image; publish the ports |
| `COVE_BASE_URL` | the address clients use, shown in clone URLs and links |
| `COVE_BOOTSTRAP_ADMIN_NAME`, `COVE_BOOTSTRAP_ADMIN_EMAIL` | the first administrator; ignored once one exists |
| `COVE_BOOTSTRAP_TOKEN_FILE` | where the first token goes (0600) |
| `COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE` | optional web password, read from a file (a Docker secret) |

Any other key of [config.md](../config.md) is an environment variable the same way. The health check is
`/ferabido-cove healthcheck`. Backups: `docker exec ferabido-cove /ferabido-cove backup /data/backups/x.tar.gz`
works on the running container; restore needs an empty volume ([backup.md](backup.md)).
The image build is `Dockerfile` (from source) and `docker/Dockerfile.release` (from the release binaries);
`scripts/container-test.sh <image>` tests an image and runs in the release workflow.
