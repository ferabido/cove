# FAQ

**Does it need git installed?** No. Git runs in process through the ferabido library; the server starts no program.

**Which database?** SQLite in the data directory. One file, backed up with `ferabido-cove backup`.

**Can I import from Gitea or GitHub?** Yes: repositories with issues, pull requests and releases from Gitea, Forgejo, Gogs, GitHub and GitLab, and a whole Gitea instance from its data directory. See [migration-from-gitea.md](migration-from-gitea.md).

**Is the REST API Gitea-compatible?** Yes, `/api/v1` follows Gitea's description (1.24.5) so that `tea`, the Gitea SDKs and CI servers work. Differences are listed in [api.md](api.md).

**How do I reset the administrator?** `ferabido-cove admin user ...` acts on the data directory directly or through
the control socket of the running server (see `ferabido-cove admin --help`); `admin token create` issues a new token.

**HTTPS without a proxy?** Yes, with certificate files, [reverse-proxy.md](operations/reverse-proxy.md). No
ACME.

**Port 2222 is taken.** Set `COVE_SSH_LISTEN` or `ssh.listen`, or `ssh.enabled = false`.

**Where is the log?** Standard error; `journalctl -u ferabido-cove`. The last entries are also an MCP tool
(`get_recent_log_entries`).

**How do I know the instance is healthy?** `ferabido-cove doctor`, `/readyz`, [monitoring.md](operations/monitoring.md).
