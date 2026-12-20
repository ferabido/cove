# Administrator guide

| Task | Where |
|---|---|
| First start, token, MCP connection | [quick-start.md](quick-start.md) |
| Install: binary, container, systemd service | [operations/install.md](operations/install.md), [operations/container.md](operations/container.md) |
| Configuration (file, environment, flags; every setting) | [config.md](config.md) |
| HTTPS, reverse proxies, sub-path | [operations/reverse-proxy.md](operations/reverse-proxy.md) |
| Backup and restore | [operations/backup.md](operations/backup.md) |
| Upgrade and rollback | [operations/upgrade.md](operations/upgrade.md) |
| Health, metrics, logs | [operations/monitoring.md](operations/monitoring.md) |
| Users, organizations, repositories, jobs, settings | the administration area `/-/admin`; the CLI `ferabido-cove admin` |
| Maintenance and repair | `ferabido-cove maintain`, `ferabido-cove doctor [--repair]` ([dev/operations.md](dev/operations.md)) |
| Sign-in sources: OIDC, OAuth2, LDAP, SMTP, reverse-proxy header | [dev/auth-sources.md](dev/auth-sources.md), [dev/reverse-proxy-auth.md](dev/reverse-proxy-auth.md) |
| Host OpenSSH instead of the built-in SSH server | [dev/transport-auth.md](dev/transport-auth.md) |
| E-mail (notifications, password reset, incoming mail) | [dev/mail.md](dev/mail.md) |
| Signing key of the instance, require-signed commits | [dev/signing.md](dev/signing.md) |
| PostgreSQL, S3 storage | [dev/database.md](dev/database.md), [dev/postgres.md](dev/postgres.md) |
| Actions runners | [dev/actions.md](dev/actions.md) |
| Moving from Gitea | [migration-from-gitea.md](migration-from-gitea.md) |
| Security: policy, threat model, hardening advice | [../SECURITY.md](../SECURITY.md), [security/threat-model.md](security/threat-model.md) |
| Versions, upgrades, compatibility promises | [release/versioning.md](release/versioning.md) |
| Performance numbers | [perf/README.md](perf/README.md) |

Run `ferabido-cove doctor` after every restore and upgrade. Keep agents on narrow tokens: read-only or restricted
to repositories wherever possible ([security/threat-model.md](security/threat-model.md), agent interface).
