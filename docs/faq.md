# FAQ

**Does it need git installed?** No. Git runs in process through the rgit library; the server starts no program.

**Which database?** SQLite in the data directory. One file, backed up with `rgit-cove backup`.

**Can I import from Gitea or GitHub?** Migration tools are on the roadmap, not in 0.1.

**Is the REST API Gitea-compatible?** Planned after the web interface; 0.1 offers MCP, the web interface and
git over HTTP and SSH.

**How do I reset the administrator?** `rgit-cove admin user ...` acts on the data directory directly or through
the control socket of the running server (see `rgit-cove admin --help`); `admin token create` issues a new token.

**HTTPS without a proxy?** Yes, with certificate files, [reverse-proxy.md](operations/reverse-proxy.md). No
ACME in 0.1.

**Port 2222 is taken.** Set `COVE_SSH_LISTEN` or `ssh.listen`, or `ssh.enabled = false`.

**Where is the log?** Standard error; `journalctl -u rgit-cove`. The last entries are also an MCP tool
(`get_recent_log_entries`).

**How do I know the instance is healthy?** `rgit-cove doctor`, `/readyz`, [monitoring.md](operations/monitoring.md).
