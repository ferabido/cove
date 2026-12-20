# Mirrors, import and adoption (E18)

Code: `cove_core::mirrors` (pull and push mirrors, shared helpers), `cove_core::repos::import` and
`cove_core::repos::adopt`, `cove-git` (`mirror.rs`: the transfers; see [transport.md](transport.md)),
`ferabido-cove` (`ssh_client.rs`, the job handlers, `[mirrors]` settings), tools in `cove-mcp`
(`tools/mirrors.rs`, `adopt_repositories` in `tools/admin.rs`), the web pages `repo_import.rs` and
`repo_mirrors.rs`, the REST routes in `cove-api/src/routes/mirrors.rs`.

## Import by URL (E18.1)

`import_repository` creates a repository from the branches and tags of a remote over `http(s)`. The slow
transfer runs **first**, into `<data>/staging/<token>.git`, with no transaction open. Then one unit of work
checks the name again, inserts the row, moves the staging directory to the repository's place and commits;
a failed commit moves the directory to the trash. A failed or cancelled transfer removes its staging directory
(a guard does it when the future is dropped). Progress is reported through a callback (`TransferProgress`);
the MCP tool turns it into progress notifications. With `mirror` the import also creates the pull mirror row.

## Pull mirrors (E18.2)

A repository is a mirror when `pull_mirrors` has a row for it (`Repository::is_mirror`, computed in the
repository query). `repos::access::decide` refuses every content write for a mirror with
`repository_is_mirror` (HTTP 423); only the synchronisation writes.

- The job `mirror.pull` (`{repo, manual}`) runs `pull_remote`: branches and tags become equal to the remote's,
  forced updates included, deleted references are pruned; `HEAD` follows the remote's default branch. It then
  records the push like any push (`record_push`, `RepositoryPushed`, pull request tracking) and queues the
  push mirrors of the mirror.
- The job `mirror.tick` (every 30 s, scheduled by `ferabido-cove`) queues the due pull and push jobs; a unique key
  per mirror keeps one job per mirror.
- A failed synchronisation does not fail the job: it is recorded (`last_error`, `failures`), the next try is
  after `interval` or a back-off (at most a day), and the owner gets the event `repository.mirror_sync_failed`
  on the first failure and then every tenth (mail is not sent yet).
- "Synchronise now" queues the job with `manual` set (runs although the schedule is off).

## Push mirrors (E18.3)

At most ten per repository. A push mirror is pushed after every change of references (`ReceiveHooks::record`
and pull synchronisations call `push::queue_after_push`, which marks the mirrors dirty and queues a job two
seconds later, so a burst is one push), on its interval, and on request. The job clears `dirty_since` only up
to the time the push started, so changes made during a push get their own. A push after a change that fails
fails the job, and the job system retries with its back-off.

For `ssh://` and scp-like URLs a key pair is made per mirror (Ed25519). The public key is shown to be added to
the remote as a deploy key; the host key seen at the first successful connection is stored and must match from
then on. The SSH client is `ferabido-cove::ssh_client` (russh, no `ssh` binary), plugged into the library through
the connector.

## Secrets and the guard

- Passwords and tokens, and private keys, are sealed with the instance key (`auth_sources::secrets`,
  `enc:v1:`) and are never part of a result, an event, a log line or an error text. Error texts of transfers
  are one short line made in `cove-git` without the URL's credentials.
- Every outbound transfer first passes `mirrors::guard`: the host is resolved and checked by the webhook
  sender (`WebhookSender::check_remote`): non-public addresses are refused unless the host is listed in
  `webhooks.allowed_hosts`. The SSH client connects to the addresses it checked itself. For `http(s)` the
  library resolves the name again when it connects: a DNS answer that changes in between is a known gap
  (see [transport.md](transport.md)). Redirects and proxies are off.

## Adoption (E18.4)

`repos::adopt_repositories` (CLI `ferabido-cove admin repo adopt`, MCP `adopt_repositories`; administrators only)
takes one bare repository or a tree `<owner>/<name>.git`. The check of the name comes before the first byte
moves. Modes: `move` (rename, copy and delete across file systems), `copy`, `hardlink` (same file system).
Sources with symbolic links, or inside the data directory, are refused. The files go to the staging directory
first and are installed like an import.

## Settings

`[mirrors]` in the configuration: `min_interval_secs` (600), `default_interval_secs` (8 h), `timeout_secs`
(3600). Hosts follow `webhooks.allowed_hosts`.

## Tests

`crates/cove-test/tests/mirrors.rs` (two servers: import with and without login, a cancelled import, a
changing upstream with a force-pushed and a deleted branch, schedule, read-only, failure reporting, push
mirrors over HTTP and SSH), `adopt.rs`, `crates/cove-mcp/tests/mirrors_tools.rs`,
`crates/cove-web/tests/mirrors_web.rs`, the contract check for `/repos/migrate` and the mirror routes.
