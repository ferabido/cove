# Signed commits (E20.4 to E20.7)

Users register signing keys, the server verifies signed commits and tags in-process, signs what it creates
itself, and a branch rule can require signed commits. No `gpg` or `ssh-keygen` runs on the server.

## Keys (E20.4)

`cove_core::signing` (`keys.rs`): `add_signing_key`, `list_signing_keys`, `get_signing_key`,
`delete_signing_key`. Tables `signing_keys`, `signing_key_ids` (the key ids and subkeys that may sign) and
`signing_key_emails` (migration 0150).

- **OpenPGP**: an armored public key block. Public keys only: a secret key block is refused (`secret_key`).
  The addresses of the user IDs are listed with whether the owner has them verified.
- **SSH**: a public key line, or the id of a key of the SSH key store ([ssh-keys.md](ssh-keys.md)) marked for
  signing (`ssh_key`); deleting the store key removes the signing key.
- A key belongs to one account (`key_taken` for another user's); adding your own key again refreshes it (a
  new expiry date, a revocation). At most 50 keys per user. Events: `gpg_key.added`, `gpg_key.deleted`.

## Verification (E20.5)

`verify_signatures`, `verify_revision`, and `Commit.signature` in `get_commit` (lists do not verify: query
budgets). Result: state `verified` / `unverified` / `unsigned`, a reason code, the signer, the key.

Reasons: `valid`, `instance_key`, `unsigned`, `unknown_key`, `bad_signature`, `expired_key`, `revoked_key`,
`not_yet_valid_key`, `key_not_for_signing`, `email_mismatch`, `signer_disabled`, `unsupported_format`,
`unsupported_algorithm`, `malformed`.

- **Trust model** (setting): `collaborator` (default) accepts a valid signature of any registered key of an
  active user; `committer` also needs the committer address to be a verified address of the owner (OpenPGP:
  also a user ID of the key).
- **Cache**: table `signature_cache` (migration 0151), keyed by object id and the key-set version (meta key
  `signing.key_set_version`, bumped when a key is added or deleted, an address is verified or removed, the
  trust model changes). Unsigned results are not cached; rows older than 30 days are purged on write. The
  commit page's `ETag` includes the version.
- **OpenPGP verifier**: `signing/openpgp.rs`, a small reader of what git produces: v4 keys and signatures,
  RSA (SHA-256/512), ECDSA P-256/384/521, EdDSA (legacy and native Ed25519), SHA-224..512 (SHA-1 signatures
  are refused), self-certifications, subkey binding signatures with the signing flag, key expiry, key and
  subkey revocation. Expiry is judged at the signature's creation time, so a result does not change with the
  clock. Primitives come from `ssh-key` (already in the build through the SSH server), `sha2`, `sha1`
  (fingerprints only) and `signature`. rPGP (`pgp`) was tried and rejected: it pulls `rsa`, `crypto-bigint`
  and `curve25519-dalek` versions that `cargo deny check advisories` fails. Not supported: v6 keys, X.509
  (`unsupported_format`), secret keys. Fixtures in `signing/testdata` were made once with GnuPG; tests run
  nothing.
- **SSH signatures**: `ssh_key::SshSig`, namespace `git`.

## Instance signing (E20.6)

`signing_storage(ctx, actor)` returns the repository storage with a signer when the rule says so; the commit
service, patch, merge, squash and branch update call it. Rule setting: `never` (default), `always`,
`verified_users` (the acting user has a verified address). The key is an Ed25519 key made on first use from a
random seed stored in `meta`; `instance_signing_key` returns the public line and a line for git's
`gpg.ssh.allowedSignersFile`. Such commits verify as `instance_key`. Settings: admin only
(`get_signing_settings`, `update_signing_settings`, web `/-/admin/signing`).

Limit: commits made by rebase merges and rebase updates (`replay_onto`) are not signed.

## Require signed commits (E20.7)

Branch protection option `require_signed_commits` (migration 0153; branch rules only). `git_receive`
pre-receive reads the signatures of the new commits of a push (at most 200; more are refused) and refuses
the push with `signed_commits_required` and the first commit's reason. Administrators are bound only with
`enforce_admins`; the system actor and the instance's own commits are not.

ferabido gap: the library cannot read the signature of an object that is still in the push quarantine, so
`cove-git` calls `ferabido_porcelain::signature::commit_signature` on the raw bytes and parses the author and
committer header lines itself (`receive.rs`). Replace by a library call when one exists.

## Interfaces

MCP: `add_signing_key`, `list_signing_keys`, `delete_signing_key` (toolset `users`), `verify_signatures`
and `signature` in `get_commit` (`code`), `get_signing_settings`, `update_signing_settings` (`users`),
`require_signed_commits` in the protection tools. Web: the keys settings page, the commit page, the admin
page, the protection form. REST: `/user/gpg_keys`, `/users/{username}/gpg_keys` (Gitea's GPG key shape; SSH
keys can be added too), `verification` in commit JSON, `require_signed_commits` in branch protections.
