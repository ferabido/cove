# Migrating from Gitea

ferabido-cove follows Gitea's URL shapes, REST API (`/api/v1`, version 1.24.5) and webhook payloads, so most of
what points at Gitea keeps working after the move. There are two ways in.

## One repository at a time, from a running forge

Works from Gitea, Forgejo, Gogs, GitHub and GitLab. Use the MCP tool `migrate_repository` or `POST /api/v1/repos/migrate`
with the service name (the web form "Import a repository" does the plain git import by URL, without issues). What is copied: the git data (all
branches and tags), labels, milestones, issues and pull requests with their comments, releases with their
files, authors and times, and issue numbers. A source token (for private repositories) is sealed with the
instance key and sent only to the source's own address.

A migration is a job you can watch (`get_migration`), cancel (`cancel_migration`) and continue
(`resume_migration`); running it again copies only what is new. Users are mapped by verified e-mail address;
a login that has no match becomes a disabled placeholder account `<login>-<service>`. Not copied: reviews and
line comments, reactions, time tracking, projects, LFS objects. Details and limits:
[dev/migrate.md](dev/migrate.md).

## A whole Gitea instance

```sh
ferabido-cove admin gitea-import /path/to/gitea-data --dry-run     # read and check, write nothing
ferabido-cove admin gitea-import /path/to/gitea-data               # copy
```

The Gitea database must be SQLite (convert a PostgreSQL or MySQL database first). Repositories are copied,
the source is left alone. Users keep name, e-mail, full name, administrator flag and state, organizations
get their owners, and releases, issues, pull requests, comments and stars follow. Passwords in the PBKDF2 and
Argon2id formats keep working and are replaced by the instance's hash at the next sign-in; bcrypt and scrypt
hashes cannot be used, those users reset their password. Not imported: SSH keys, webhooks, watches, teams
beyond the owners, reviews, wikis. The report lists everything that was skipped.

## After the move

1. Point clients at the new address; clone, fetch and push URLs have the same shape (`<owner>/<repo>.git`).
2. Tokens do not carry over: create new access tokens (scoped) for CI servers and tools.
3. `tea`, Renovate, Woodpecker and Drone work against `/api/v1` unchanged; tested clients and settings are in
   [integrations.md](integrations.md).
4. Page links (`src/branch/...`, `issues/7`, `releases/download/...`, `.keys`) keep their shape, so bookmarks
   and links in documents still resolve.
5. Run `ferabido-cove doctor` and take a first [backup](operations/backup.md).

What differs on purpose (for example private by default): [dev/api.md](dev/api.md) and the table at the end of
[concept/01-features.md](concept/01-features.md).
