# Install

## Binary

Release archives contain one static binary (no libraries needed; musl) for Linux x86_64 and aarch64, and one
for macOS on Apple silicon. Check the archive against `SHA256SUMS`; the SBOM (`rgit-cove.cdx.json`,
CycloneDX) lists every dependency.

```sh
sha256sum -c SHA256SUMS --ignore-missing
tar xzf rgit-cove-<version>-x86_64-unknown-linux-musl.tar.gz
sudo install rgit-cove-*/rgit-cove /usr/local/bin/
rgit-cove --version
```

From source: `cargo build --release -p rgit-cove` (Rust toolchain from `rust-toolchain.toml`).

## Container

See [container.md](container.md).

## As a service (systemd)

```sh
sudo rgit-cove service install --with-backup-timer           # writes the unit (and the backup timer) to /etc/systemd/system
sudo rgit-cove service install --with-backup-timer --print   # only shows them
```

The command creates no user and starts nothing: create the user (`useradd --system --home /var/lib/rgit-cove
rgit-cove`), then `systemctl enable --now rgit-cove`. The unit runs as that user with a hardened sandbox
(`NoNewPrivileges`, `ProtectSystem=strict`, only the data directory writable, no capabilities; a listen
port below 1024 adds `CAP_NET_BIND_SERVICE` only). With `--with-backup-timer` a timer runs `rgit-cove backup`
daily into `--backup-dir`. Options: `rgit-cove service install --help`.

## Configuration

Settings come from defaults, a TOML file (`--config`, `COVE_CONFIG`, or `./config.toml`), `COVE_*`
environment variables and flags, in that order of precedence from weakest to strongest. Every key:
[config.md](../config.md). A running instance's settings that change at run time (registration, limits,
mail, ...) are kept in the database and changed with the MCP tool `update_instance_settings`.

## Health

`GET /healthz` answers 200 when the process serves; `GET /readyz` also checks the database and answers 503
while the server drains at shutdown. `rgit-cove healthcheck` does the same from the command line (exit code
for container and systemd checks). `/metrics` is off until `metrics.enabled = true`, see
[monitoring.md](monitoring.md).
