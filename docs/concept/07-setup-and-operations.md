# 07 – Setup and operations

Goal: from download to a working instance in under a minute, with nothing installed but the binary.

## First start

```
$ ./ferabido-cove
ferabido-cove 0.1.0
  data      ./data (created)
  http      http://0.0.0.0:3000   MCP at /mcp
  ssh       0.0.0.0:2222
  no administrator yet - create one:  ferabido-cove admin user create --admin --email <address> <name>

$ ./ferabido-cove admin user create --admin --email florian@example.com florian
  user florian created (administrator)
  password (shown once): ...
  access token (shown once): cove_...
  connect an MCP client:  claude mcp add --transport http ferabido http://localhost:3000/mcp --header "Authorization: Bearer cove_..."
```

In a container the administrator comes from bootstrap environment variables (`COVE_BOOTSTRAP_ADMIN_NAME`,
`COVE_BOOTSTRAP_ADMIN_EMAIL`, `COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE`, `COVE_BOOTSTRAP_TOKEN_FILE`): at start,
while the instance has no administrator, it is created and its access token is written to the token file
(mode 0600), never to the log; once an administrator exists the variables are ignored. Once an administrator
exists, the banner of `serve` ends with the `claude mcp add` line for the instance's endpoint; the
configurations of other clients are in [docs/mcp/clients.md](../mcp/clients.md). From M19 on a browser shows a
setup page instead, protected by a one-time token printed at start. Until an administrator exists nothing
but the health endpoint and the setup path answers.

## Configuration

Nothing is required. Values are layered: built-in defaults, then an optional `config.toml`, then
environment variables `COVE_*`, then command line flags. `ferabido-cove config show` prints every effective
value with its source. Unknown keys are errors.

```toml
# config.toml - every line is optional
base_url = "https://git.example.org"
data_dir = "/var/lib/ferabido-cove"

[http]
listen = "0.0.0.0:3000"
tls_cert_file = "/etc/ferabido-cove/fullchain.pem"   # with tls_key_file; ACME is not built in (docs/operations/reverse-proxy.md)

[ssh]
listen = "0.0.0.0:2222"

[interfaces]
mcp = true
web = true
api = true
```

Settings that an administrator changes at runtime (instance name, registration policy, default visibility,
limits) live in the database and are edited through MCP tools, the CLI and the admin pages. A value fixed
in the file or the environment is shown read-only with its source.

## Data directory

```
data/
  ferabido-cove.db        SQLite database (WAL)
  VERSION               layout version
  lock                  held by the running instance
  secret.key            instance secret, mode 0600
  control.sock          local control socket (admin CLI, local MCP)
  repos/ab/<id>.git     bare repositories, stored by id
  pools/<id>.git        object pools of fork networks (M15)
  trash/                deleted repositories until the grace period ends
  attachments/          content-addressed files (later also lfs/, packages/, artifacts/)
  ssh/                  host keys
  cache/                derived data; may be deleted at any time
  backups/              automatic database copies before migrations
```

Everything the instance owns is here. Moving the directory moves the instance.

## Operations

| Task | How | Milestone |
|---|---|---|
| Backup | `ferabido-cove backup <file>` on the running server: database snapshot, then repositories and files | M09 |
| Restore | `ferabido-cove restore <file>` into an empty data directory | M09 |
| Upgrade | Replace the binary and start it. Migrations run automatically after a copy of the database. A database from a newer version is refused | M09 |
| Check | `ferabido-cove doctor` compares database and disk and repairs simple findings | M09 |
| HTTPS | Built in: certificate files or ACME | M09 |
| Service | `ferabido-cove service install` writes a hardened systemd unit | M09 |
| Container | Image from scratch, non-root, volume `/data` | M09 |
| Reverse proxy | Trusted proxy setting; examples for Caddy, nginx, Traefik; sub-path hosting | M09 |
| Maintenance | Scheduled gc, repack, commit-graph and bitmaps through the library; never blocks pushes | M09 |
| Monitoring | `/healthz`, `/readyz`, protected Prometheus metrics | M09 |
| Administration | Everything through `ferabido-cove admin ...` and the `admin` MCP toolset; pages in M25 | M02, M09, M25 |

## Requirements

Linux x86_64 or aarch64 (static musl binary), macOS for development. Windows as a server platform is
decided after 0.3 ([11](11-risks-and-open-questions.md)). Targets: start in under 100 ms, under 50 MB idle
memory, a binary of a few tens of megabytes.

## Scale

One process with one data directory serves small and medium instances. For large instances PostgreSQL and
S3-compatible object storage are options from M47 on. Clustering is not a goal.
