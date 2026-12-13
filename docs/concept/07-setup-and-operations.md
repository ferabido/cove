# 07 – Setup and operations

Goal: from download to a working instance in under a minute, with nothing installed but the binary.

## First start

```
$ ./rgit-server
rgit-server 0.1.0
  data      ./data (created)
  http      http://0.0.0.0:3000   MCP at /mcp
  ssh       0.0.0.0:2222
  no administrator yet - create one:  rgit-server admin user create --admin <name>

$ ./rgit-server admin user create --admin florian
  user florian created (administrator)
  access token (shown once): rgs_...
  connect an MCP client:  claude mcp add --transport http rgit http://localhost:3000/mcp --header "Authorization: Bearer rgs_..."
```

In a container the administrator comes from bootstrap environment variables. From M19 on a browser shows a
setup page instead, protected by a one-time token printed at start. Until an administrator exists nothing
but the health endpoint and the setup path answers.

## Configuration

Nothing is required. Values are layered: built-in defaults, then an optional `config.toml`, then
environment variables `RGS_*`, then command line flags. `rgit-server config show` prints every effective
value with its source. Unknown keys are errors.

```toml
# config.toml - every line is optional
base_url = "https://git.example.org"
data_dir = "/var/lib/rgit-server"

[http]
listen = "0.0.0.0:3000"
tls = "acme"                 # or { cert = "...", key = "..." }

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
  rgit-server.db        SQLite database (WAL)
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
| Backup | `rgit-server backup <file>` on the running server: database snapshot, then repositories and files | M09 |
| Restore | `rgit-server restore <file>` into an empty data directory | M09 |
| Upgrade | Replace the binary and start it. Migrations run automatically after a copy of the database. A database from a newer version is refused | M09 |
| Check | `rgit-server doctor` compares database and disk and repairs simple findings | M09 |
| HTTPS | Built in: certificate files or ACME | M09 |
| Service | `rgit-server service install` writes a hardened systemd unit | M09 |
| Container | Image from scratch, non-root, volume `/data` | M09 |
| Reverse proxy | Trusted proxy setting; examples for Caddy, nginx, Traefik; sub-path hosting | M09 |
| Maintenance | Scheduled gc, repack, commit-graph and bitmaps through the library; never blocks pushes | M09 |
| Monitoring | `/healthz`, `/readyz`, protected Prometheus metrics | M09 |
| Administration | Everything through `rgit-server admin ...` and the `admin` MCP toolset; pages in M25 | M02, M09, M25 |

## Requirements

Linux x86_64 or aarch64 (static musl binary), macOS for development. Windows as a server platform is an
open question ([11](11-risks-and-open-questions.md)). Targets: start in under 100 ms, under 50 MB idle
memory, a binary of a few tens of megabytes.

## Scale

One process with one data directory serves small and medium instances. For large instances PostgreSQL and
S3-compatible object storage are options from M47 on. Clustering is not a goal.
