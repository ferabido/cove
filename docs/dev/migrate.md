# Migration from other forges (E18.5 to E18.10)

Code: `cove_core::migrate` (the service, the runner `run.rs`, the sources in `sources/`, `gitea_import.rs`),
`cove-store` (`forge_migrate.rs`, migration `0155_forge_migrations.sql`), the job `migrate.run` in
`ferabido-cove/src/jobs.rs`, tools in `cove-mcp/src/tools/migrate.rs` (toolset `mirrors`), the REST route
`POST /repos/migrate` in `cove-api/src/routes/mirrors.rs`. Test helper: `cove_test::FakeApi` with the
hand-written fixtures in `crates/cove-test/fixtures/migrate/`.

## Framework (E18.5)

A migration is a row (`forge_migrations`) plus a job. The steps are `git` (the import by URL of M36: branches
and tags), `labels`, `milestones`, `issues`, `pulls`, `releases` (with their files), `wiki`. Each step reads the
source one page at a time; the page is written in one transaction together with the new position (step and
page), so any stop loses at most the page in progress. `resume_migration` continues; on a finished migration it
starts a new pass that copies only what is new.

- **Idempotent.** `forge_migration_items` maps every copied item (`label`, `milestone`, `issue`, `pull`,
  `comment`, `release`) to the local row; items found there are skipped. Release files are skipped when the
  release has a file of that name.
- **Numbers, authors, times.** Issues keep their number (the repository's counter is raised to the highest),
  authors and creation, update and closing times. A number that is in use (GitLab numbers merge requests
  separately) gets the next free one. References like `#7` in text are not rewritten.
- **Users.** `forge_migration_users` maps a source login to a local user: by verified e-mail address (when the
  source shows one), by name only with `map_users_by_name`, else a placeholder `<login>-<service>` (disabled, no
  password, address `@placeholder.invalid`; nobody can sign in as it).
- **Cancellation.** `cancel_migration` sets a flag read before every page; a queued or failed migration is
  cancelled at once.
- **Rate limits.** `Retry-After`, `X-RateLimit-Reset` and `RateLimit-Reset` are honoured: waits up to a minute
  are slept (four tries); longer ones fail the migration (`failed`, resumable) with the wait in the error.
- **Secrets and the guard.** The token is sealed with the instance key (`auth_sources::secrets`), sent only in a
  header to the API's own origin (`Authorization: Bearer`, GitLab `PRIVATE-TOKEN`), never in a URL, event, log or
  error text. Every request, and every hop of a file download redirect, passes `WebhookSender::check_remote`
  (setting `webhooks.allowed_hosts`). Redirects of API calls are refused; a download follows three, without the
  token to another host.
- **REST.** `POST /repos/migrate` with `service` `gitea`, `forgejo`, `gogs`, `github` or `gitlab` runs the
  migration inside the request and answers the repository (`422` when it fails); `git` stays the plain import.
  `lfs` and other services are `422`.

Not copied: reviews and line comments of pull requests, reactions, time tracking, projects, wikis (no wiki
storage yet; the step records a note), LFS objects, GraphQL-only data of GitHub.

## Sources (E18.6 to E18.8)

| Source | API | Notes |
|---|---|---|
| Gitea, Forgejo | `/api/v1/repos/{path}/...` | issues `type=issues`, pulls with merge data, release assets by `browser_download_url` |
| Gogs | same, no pull request API | pulls step is skipped |
| GitHub | `api.github.com` or `<host>/api/v3` | `/issues` also lists pull requests, they are skipped there; asset download through the asset API with `Accept: application/octet-stream` (redirect) |
| GitLab | `<host>/api/v4/projects/<url-encoded path>` | issues and merge requests by `iid`, `system` notes are not comments, release links are the files |

The page is the last one when it holds fewer items than the page size (Gitea 50, others 100; `page_size` option).
GraphQL is not used: everything copied is in the REST APIs.

## Tests

`crates/cove-test/tests/migrate.rs`: the three fixtures against a fake API server and a second ferabido-cove server
for the git data, a second run that changes nothing, resume after a failure with paging, rate limits, the job,
the guard and the input checks, switched-off parts, mapping users by name.

## Gitea instance import (E18.9)

`ferabido-cove admin gitea-import <data-dir> [--database <file>] [--dry-run]` (administrator or CLI only). Offline:
the Gitea SQLite database (`gitea.db`) is opened read-only by `cove_store::gitea_db`, repositories are
**copied** from `gitea-repositories/` (the source stays), release files come from `attachments/`.
PostgreSQL and MySQL Gitea databases are not read directly: convert them to SQLite first. A dump archive is
not read either; unpack it and give the data directory.

- Users keep name, e-mail, full name, administrator flag and state; organizations are created with the
  members of their `owners` team as first owner. Existing names are reused, taken e-mail addresses are
  replaced by `<name>@imported.invalid` (noted).
- Passwords: PBKDF2-HMAC-SHA256 (`pbkdf2`, `pbkdf2$i$len`, `pbkdf2_v1/v2/hi`) and Argon2id hashes are stored as
  `gitea:<algo>:<salt>:<hex>`; `users::password::verify` checks them and answers "rehash", so the next sign-in
  replaces them by the instance's Argon2 hash. bcrypt and scrypt hashes are not supported: the user has no
  password and needs a reset (the report names them).
- Per repository one migration row (service `gitea_instance`) runs the framework with a source that reads the
  dump, so labels, milestones, issues, pull requests, comments, releases with files and the idempotency are the
  same as for the API sources. Stars are imported at the end. A repository imported before is found again
  (`find` by owner and `owner/name`) and left alone.
- Not imported (noted in the report): SSH keys, webhooks, watches, team structure and organization members,
  reviews and line comments, wikis.
- The dry run reads and checks and writes nothing; the report lists counts found and counts created, and notes.

Test: `crates/cove-test/tests/gitea_import.rs` (fixture database, sign-in with the old password, second run).

## URL compatibility (E18.10)

The page URLs of ferabido-cove follow Gitea's shapes from the start (`src/branch|tag|commit/...`, `raw/...`,
`commits/branch|tag|commit/...`, `commit/<sha>[.diff|.patch]`, `issues/<n>`, `pulls/<n>`, `releases`,
`releases/tag/<tag>`, `releases/download/<tag>/<file>`, `archive/<ref>.zip|.tar.gz`, `compare/a...b`, clone URLs
`<owner>/<repo>.git`). E18.10 adds the shapes that were missing: `/<user>.keys` (public SSH keys, plain text),
`/<user>.gpg` (empty: no GPG keys are stored), `/user/avatar/<name>/<size>` (redirect to `/-/avatar/<name>`)
and `/avatar/<hash>`, `/avatars/<hash>` (the identicon of the hash; migrated pictures do not carry Gitea's
hashes). The list of links is `crates/cove-test/fixtures/links/gitea.txt` (path, expected status), run by
`crates/cove-test/tests/gitea_links.rs`; a new Gitea shape is added there first.
