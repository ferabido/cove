# Git LFS (E19, M38)

Code: `cove_core::lfs` (rules), `cove_transport::lfs` (HTTP), `cove_store::lfs` (tables `lfs_objects`,
migration 0160). Settings: `lfs.*` ([config.md](../config.md)).

## Batch API and basic transfer (E19.1)

- **Routes**, below `/{owner}/{repo}[.git]/info/lfs`: `POST objects/batch`, `GET objects/{oid}`,
  `PUT objects/{oid}/{size}`, `POST verify`. Bodies and answers are `application/vnd.git-lfs+json`.
- **Storage.** An object is named by its SHA-256 (the oid). The bytes are in the object store of the
  attachments (equal content once); a row of `lfs_objects` says that a repository holds the object. A
  repository reaches only objects it has a row for, so knowing an oid gives nothing: an upload must send the
  bytes, and the server hashes them and checks size and oid before it writes the row. The cleanup job of the
  attachments keeps every object some repository has a row for (`blob_in_use`).
- **Access** is the access of git: download = read of the code, upload and verify = write; anonymous reads of
  public repositories work. Credentials are those of `git_auth` (Basic with password or token, Bearer), or an
  LFS bearer token.
- **Tokens.** When somebody is signed in, every action of a batch answer carries
  `Authorization: Bearer lfs_...`: short-lived (`lfs.token_ttl_secs`, default 15 minutes), bound to the actor,
  the repository and the operation (an upload token also downloads), kept in memory as a hash. The same
  tokens serve `git-lfs-authenticate` over SSH.
- **Limits.** `lfs.max_object_mb` and `lfs.repository_quota_mb`: an object that does not fit is answered per
  object (413) in the batch, and refused again at the transfer. `lfs.enabled = false` answers 501.
- **Answers per object**: 404 (download of an unknown object), 422 (malformed oid, wrong size), 413 (limits);
  an upload that is not needed has no actions.
- The request timeout does not apply to `PUT .../info/lfs/objects/...` (the body streams as long as it takes).

## LFS over SSH (E19.2)

- `git-lfs-authenticate '<owner>/<repo>' <download|upload>` is a command of the built-in SSH server
  (`cove_core::git_ssh`, `cove_transport::ssh`). Access is decided as for `git-upload-pack` (download) or
  `git-receive-pack` (upload). The answer is one JSON line `{"header":{"Authorization":"Bearer lfs_..."},
  "href":"<base_url>/<owner>/<repo>.git/info/lfs","expires_in":N}`; the git-lfs client then talks HTTP with
  that token ([`cove_core::lfs::authenticate`]).
- **Not built:** the pure-SSH transfer `git-lfs-transfer`. It is a second protocol (pkt-lines, locks,
  object transfer on the SSH channel) and cannot be checked here without the git-lfs client; clients fall
  back to `git-lfs-authenticate`.

## Locks (E19.3)

- **Routes** below `/{owner}/{repo}[.git]/info/lfs`: `POST locks` (201, or 409 with the existing lock),
  `GET locks` (`path`, `id`, `cursor`, `limit`), `POST locks/verify` (`ours` and `theirs`), `POST
  locks/{id}/unlock` (`force`). Table `lfs_locks` (migration 0161), one lock per path.
- **Access:** creating, verifying and unlocking need write access (push), listing read access. Only the
  holder unlocks; `force` needs write access to the repository's settings (the owner and administrators).
  A lock is held by a user: a deploy key cannot lock.
- **Enforcement** is in the `pre_receive` hook (`git_receive.rs`): for every reference a push updates, the
  paths changed by the commits the push brings (`PushContext::changed_paths`: first-parent diff of the new
  commits, bounded by 5,000 commits and 20,000 paths) are checked against the locks; a path locked by
  somebody else refuses the whole push with `remote: the path <p> is locked by <user>`. Repositories without
  locks skip the check. Deleting a reference and pushing commits the repository has already are not looked at.
- **MCP** (toolset `lfs`): `list_lfs_locks`, `unlock_lfs_file` (breaks any lock, needs write access to the
  settings).

## LFS in the code services and the UI (E19.4)

- **Pointers resolve.** `code::stat_path`, `read_file` and `read_raw` look up a pointer's oid in the
  repository's `lfs_objects` (`lfs::holds`: same oid and size, LFS switched on). When it is there, the
  file reads as the real content: `kind` is `text` or `binary`, `size` the content size, `lfs.available` is
  true; ranges are served from the object store. Without the object nothing changes (`kind` `lfs_pointer`).
  `RawFile::stream` is a boxed `RawStream`, from git or from the object store.
- **Web.** `/raw/...` and the Gitea-named `/media/...` serve the content; the file view shows it like any
  file and the explanation (`#lfs`) only for a missing object. The editor refuses pointer files
  (`file_edit.not_lfs`). Settings page `/{owner}/{repo}/settings/lfs`: usage and quota, the objects (delete),
  the file locks (break).
- **MCP** (toolset `lfs`): `get_lfs_usage`, `list_lfs_objects`, `delete_lfs_object`; `read_file` reports
  `lfs.available`.
- **Cleanup.** Job `lfs.cleanup` (daily, unique): per repository, `RepoStorage::lfs_pointers` walks the
  commits of all branches and tags (each tree and blob once) and collects the pointers; rows of objects no
  pointer names and older than 24 hours are removed. A cut-short walk leaves the repository alone. The
  object store's own cleanup then frees bytes no repository holds. ferabido has no call that enumerates all
  stored objects of an existing repository, so reachability from refs is the definition of "referenced".
- **Forks** copy the parent's object rows (`cove_store::lfs::copy_all`).

## LFS in imports, mirrors and archives (E19.5)

- **Remote LFS server.** For an `http(s)` remote the LFS endpoint is `<url>.git/info/lfs` (the git-lfs
  rule), with the credentials of the import or mirror. The HTTP is the trait `cove_core::lfs::LfsTransfer`
  (`CtxBuilder::lfs_transfer`); `ferabido-cove` implements it on the webhook sender, so the same address guard
  applies (`webhooks.allowed_hosts`), nothing follows redirects and no proxy is used. Downloads go through a
  staging file and are hashed against the oid before the object is recorded.
- **Import and pull mirror:** after the commits arrive, `RepoStorage::lfs_pointers` collects the pointers
  of all refs; objects the repository does not hold are fetched (batch `download`, basic transfer). The scan
  covers the whole history on every pull (trees and blobs seen once): cost grows with the history, not with
  the change.
- **Push mirror:** before the refs are pushed, the objects the repository holds and the remote lacks are
  uploaded (batch `upload`, `PUT`, `verify`).
- A failure of one object is logged and does not fail the import or synchronisation; the next one retries.
  SSH remotes carry no LFS objects (the server does not speak `git-lfs-authenticate` as a client).
- **Archives:** the instance setting `lfs.archive_include` (off by default) makes `.tar` and `.tar.gz`
  archives carry the content of files whose object the repository holds. The library's archive is written
  first and rewritten entry by entry (`lfs/archive.rs`); `.zip` archives keep the pointers (no zip writer,
  and ferabido's archive call has no content filter). The cache key includes the setting.
- **Tests:** `crates/cove-test/tests/lfs_mirrors.rs` runs a second server as the remote LFS server.

## Client test matrix (E19.6)

- `crates/cove-test/tests/lfs_client.rs` runs the real `git-lfs` (found through `COVE_TEST_GIT_LFS` or
  `PATH`; `cove_test::git_lfs_dir`, `cove_test::path_with` put it in front of the isolated `PATH`) with the
  machine's `git` and OpenSSH: track, commit and push, clone and smudge, `git lfs lock`, `locks` and
  `unlock`, a push refused for a locked path, and the SSH way through `git-lfs-authenticate`. Without the
  client a test prints a notice and returns; with `COVE_TEST_REQUIRE_CLIENTS=1` it fails.
- The protocol-level tests (`lfs_http.rs`, `lfs_ssh.rs`, `lfs_content.rs`, `lfs_mirrors.rs`) need no client
  and speak the protocol themselves, so the server side is covered where `git-lfs` is not installed.
- CI: job `lfs-clients` in `.github/workflows/ci.yml` runs the files above with the distribution's
  `git-lfs` and two pinned releases (the workflow is disabled until the CI milestone enables it).
