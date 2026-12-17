# Documentation

| For | Start here |
|---|---|
| Trying it out | [quick-start.md](quick-start.md) |
| People using the forge | [user-guide.md](user-guide.md) |
| Administrators | [admin-guide.md](admin-guide.md), [operations/](operations/install.md), [config.md](config.md) |
| Agents and MCP clients | [mcp-guide.md](mcp-guide.md), [mcp/tools.md](mcp/tools.md) |
| API clients | [api.md](api.md) |
| Coming from Gitea | [migration-from-gitea.md](migration-from-gitea.md) |
| Understanding the system | [concept/00-overview.md](concept/00-overview.md), [concept/02-architecture.md](concept/02-architecture.md), [adr/](adr/0001-scope-and-compatibility.md) |
| Security | [../SECURITY.md](../SECURITY.md), [security/threat-model.md](security/threat-model.md), [security/review-1.0.md](security/review-1.0.md) |
| Versions and releases | [release/versioning.md](release/versioning.md), [release/checklist.md](release/checklist.md), [../CHANGELOG.md](../CHANGELOG.md) |
| Contributors | [dev/README.md](dev/README.md) |
| Questions | [faq.md](faq.md) |

## A page for every feature

The features are those of [concept/01-features.md](concept/01-features.md). `scripts/docs-check.py` fails
when a feature has no row here or a page below is missing.

| # | Feature | Documentation |
|---:|---|---|
| 1 | Zero configuration, embedded database, one data directory | [quick-start.md](quick-start.md), [config.md](config.md), [dev/database.md](dev/database.md) |
| 2 | Accounts, administrator bootstrap, scoped access tokens | [quick-start.md](quick-start.md), [user-guide.md](user-guide.md), [dev/services.md](dev/services.md) |
| 3 | Repositories | [user-guide.md](user-guide.md), [dev/git.md](dev/git.md) |
| 4 | Clone, fetch and push over HTTP | [dev/transport.md](dev/transport.md), [dev/transport-auth.md](dev/transport-auth.md) |
| 5 | MCP server | [mcp-guide.md](mcp-guide.md), [mcp/design.md](mcp/design.md) |
| 6 | Read code | [dev/code.md](dev/code.md), [dev/search.md](dev/search.md) |
| 7 | Write code without cloning | [dev/code-write.md](dev/code-write.md) |
| 8 | SSH keys and git over SSH | [dev/ssh-keys.md](dev/ssh-keys.md), [dev/transport-auth.md](dev/transport-auth.md) |
| 9 | Packaging, HTTPS, backup, upgrade, maintenance, metrics | [operations/install.md](operations/install.md), [operations/reverse-proxy.md](operations/reverse-proxy.md), [operations/backup.md](operations/backup.md), [operations/upgrade.md](operations/upgrade.md), [operations/monitoring.md](operations/monitoring.md), [dev/operations.md](dev/operations.md) |
| 10 | Permissions, collaborators, deploy keys | [dev/services.md](dev/services.md), [dev/protection.md](dev/protection.md) |
| 11 | Organizations and teams, transfer | [user-guide.md](user-guide.md), [dev/services.md](dev/services.md) |
| 12 | Issues | [dev/closing-keywords.md](dev/closing-keywords.md), [user-guide.md](user-guide.md) |
| 13 | Pull requests | [dev/pulls.md](dev/pulls.md) |
| 14 | Reviews | [dev/pulls.md](dev/pulls.md) |
| 15 | Forks | [dev/forks.md](dev/forks.md) |
| 16 | Webhooks and commit statuses | [dev/hooks.md](dev/hooks.md) |
| 17 | Branch and tag protection | [dev/protection.md](dev/protection.md) |
| 18 | OAuth 2.1 for MCP clients, OAuth2 and OIDC provider | [mcp/clients.md](mcp/clients.md), [dev/auth-sources.md](dev/auth-sources.md) |
| 19 | Web UI and admin panel | [dev/web.md](dev/web.md), [admin-guide.md](admin-guide.md) |
| 20 | Notifications, password reset, address verification | [dev/notifications.md](dev/notifications.md), [dev/mail.md](dev/mail.md) |
| 21 | REST API compatible with Gitea, CI servers | [api.md](api.md), [dev/api.md](dev/api.md), [integrations.md](integrations.md) |
| 22 | Releases, attachments, archives | [dev/releases.md](dev/releases.md), [dev/attachments.md](dev/attachments.md), [dev/archives.md](dev/archives.md) |
| 23 | Web editor and uploads | [dev/code-write.md](dev/code-write.md), [dev/attachments.md](dev/attachments.md) |
| 24 | Two-factor authentication, passkeys, sessions, rate limiting, audit log | [security/threat-model.md](security/threat-model.md), [dev/auth-sources.md](dev/auth-sources.md) |
| 25 | Global search, code search, command palette | [dev/search.md](dev/search.md), [dev/code-cache.md](dev/code-cache.md) |
| 26 | Issue extras | [dev/closing-keywords.md](dev/closing-keywords.md), [user-guide.md](user-guide.md) |
| 27 | Wiki | [dev/wiki.md](dev/wiki.md) |
| 28 | Activity feeds, heatmap, insights, topics, template repositories | [dev/activity.md](dev/activity.md), [dev/event-feed.md](dev/event-feed.md) |
| 29 | Import by URL, mirrors, adoption | [dev/mirrors.md](dev/mirrors.md) |
| 30 | Migration from Gitea, GitHub, GitLab | [migration-from-gitea.md](migration-from-gitea.md), [dev/migrate.md](dev/migrate.md) |
| 31 | Git LFS | [dev/lfs.md](dev/lfs.md) |
| 32 | External sign-in | [dev/auth-sources.md](dev/auth-sources.md), [dev/reverse-proxy-auth.md](dev/reverse-proxy-auth.md) |
| 33 | Signed commits | [dev/signing.md](dev/signing.md) |
| 34 | Projects | [dev/projects.md](dev/projects.md) |
| 35 | Pull request extras | [dev/pulls.md](dev/pulls.md), [dev/protection.md](dev/protection.md) |
| 36 | Actions | [dev/actions.md](dev/actions.md) |
| 37 | Packages | [dev/packages.md](dev/packages.md) |
| 38 | PostgreSQL, S3 storage | [dev/database.md](dev/database.md), [admin-guide.md](admin-guide.md) |
| 39 | Remaining API surface, custom hooks, external OpenSSH, incoming mail | [dev/api.md](dev/api.md), [dev/hooks.md](dev/hooks.md), [dev/transport-auth.md](dev/transport-auth.md), [dev/mail.md](dev/mail.md) |
| 40 | Hardening for 1.0 | [security/review-1.0.md](security/review-1.0.md), [../fuzz/README.md](../fuzz/README.md), [perf/README.md](perf/README.md), [dev/accessibility.md](dev/accessibility.md), [dev/responsive.md](dev/responsive.md), [dev/translations.md](dev/translations.md), [mcp/review-1.0.md](mcp/review-1.0.md), [release/checklist.md](release/checklist.md) |

## Documentation site

The pages are plain Markdown and read well on GitHub. To build a site, `mkdocs.yml` at the repository root
describes the navigation for [MkDocs](https://www.mkdocs.org) (`pip install mkdocs-material && mkdocs build`
writes `site/`). The site is a convenience; nothing in the build depends on it.
