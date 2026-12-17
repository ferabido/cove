# Changelog

Format: [Keep a Changelog](https://keepachangelog.com); versions follow
[docs/release/versioning.md](docs/release/versioning.md).

## Unreleased (towards 1.0)

The milestones M00 to M49 built the forge in the order of [docs/concept/10-roadmap.md](docs/concept/10-roadmap.md).
The 1.0 notes are written from this list at the release.

### Added

- M00 to M09: server core, accounts and tokens, repositories, git over HTTP and SSH in process, the MCP
  server, reading and writing code without a clone, packaging and backup.
- M10 to M18: permissions, organizations, issues, pull requests, reviews, forks, webhooks and statuses, branch
  protection, OAuth 2.1 and OpenID Connect provider.
- M19 to M26: the web interface, administration, notifications and e-mail.
- M27, M28, M48: the REST API compatible with Gitea 1.24.5.
- M29 to M35: releases, web editor, two-factor authentication and passkeys, search, issue extras, wiki,
  activity and insights.
- M36 to M42: import, mirrors, migration from Gitea, GitHub and GitLab, LFS, external sign-in, signed
  commits, projects, pull request extras.
- M43 to M46: Actions with the unmodified act_runner, packages (M46 and M47 are listed here as planned for the release and are confirmed when the lead merges them).
- M47: PostgreSQL and S3-compatible storage.
- M49: security review, fuzz targets, performance gate, accessibility audit, responsive checks, translation
  workflow, complete documentation, release checklist.

### Changed in M49 (against the last 0.x state)

- MCP: `edit_comment` is now `update_comment`; `delete_release`, `delete_release_asset`, `delete_package`,
  `delete_lfs_object` and `unlink_linked_account` need `confirm`; the failure text of a webhook delivery is
  delimited as untrusted text.
- Security: TOTP secrets are stored sealed; OpenPGP signature times, expiry and key flags are read from the
  signed part only.
- Web: links in running text are underlined; `<html dir>` follows the language; style sheets use logical
  properties.
