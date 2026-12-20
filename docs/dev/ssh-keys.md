# SSH keys (E06.8)

`cove_core::ssh_keys` holds the public keys users register for git over SSH. Table `ssh_keys` (migration
`0035`), tools `add_ssh_key`, `list_ssh_keys`, `get_ssh_key`, `delete_ssh_key` (toolset `users`), page
`/user/settings/keys`.

## Accepted keys

One line of an OpenSSH `.pub` file. A small hand-written parser (`ssh_keys/parse.rs`, no dependency) checks
the wire format and refuses what it does not know.

| Type | Rule |
|---|---|
| `ssh-ed25519` | 32-byte key |
| `ecdsa-sha2-nistp256`, `-nistp384`, `-nistp521` | curve name matches the type, uncompressed point of the right length |
| `ssh-rsa` | modulus of 3072 to 16384 bits; shorter is `weak_key` |
| `sk-ssh-ed25519@openssh.com`, `sk-ecdsa-sha2-nistp256@openssh.com` | as above plus the application string |
| `ssh-dss` | refused: `weak_key` |
| certificates, other names | refused: `unsupported_key_type` |
| anything damaged (bad base64, trailing bytes, type in the blob differs from the text, several lines) | refused: `invalid` on field `key` |

The comment is kept as the title unless a title is given (default: the key type when there is no comment).
The fingerprint is `SHA256:` and the unpadded base64 of the SHA-256 of the blob, as `ssh-keygen -lf` prints
it (`cove_core::ssh_keys::fingerprint`).

## One key on the whole instance

`ssh_keys.fingerprint` has a unique index. The table also takes deploy keys (E05.7): `kind` is `user` or
`deploy`, a user key has `user_id`, a deploy key `repository_id` (a CHECK enforces the shape). So a key can
be a user key or a deploy key, once, and a second add is `Conflict` with `key_taken` whoever tries.
Migration `0036` adds `read_only` and `created_by` for deploy keys; `find_user_key` and `authenticate` ignore
deploy rows, `find_deploy_key` and `authenticate_deploy_fingerprint` ignore user rows.

## What the SSH server calls

```rust
// After the client's signature over the session was verified:
let actor = cove_core::ssh_keys::authenticate(&ctx, key_blob).await?;   // Actor::User of the owner
// To answer a mere offer of a key (SSH_MSG_USERAUTH_PK_OK), without recording a use:
let known = cove_core::ssh_keys::is_known(&ctx, key_blob).await?;
```

`key_blob` is the key in SSH wire format as the client sends it (the bytes inside the base64 of a `.pub`
file). `authenticate_fingerprint(&ctx, "SHA256:...")` does the same for a known fingerprint. Unknown keys
and keys of disabled users are both `Unauthenticated`. A success records the use (`last_used_at`) at most
once a minute per key.

## Deploy keys (E05.7)

A deploy key is an SSH key bound to **one repository**, read-only (the default) or read-write, for a machine
that needs that repository and no account (`cove_core::ssh_keys::{add,list,get,delete}_deploy_key`, in
`ssh_keys/deploy.rs`; tools `add_deploy_key`, `list_deploy_keys`, `get_deploy_key`, `delete_deploy_key` in the
`access` toolset, delete asks for the fingerprint as confirmation). Admins of the repository manage them (the
settings unit of the repository access rules; a token needs `write:repository`, `read:repository` to read), at
most 50 per repository (`limit_reached`). Deleting the repository deletes its keys (foreign key). Events
`deploy_key.added` and `deploy_key.deleted` go to the security log with the repository. There is no web page:
the web UI has no repository settings page yet; the page belongs there when it exists.

Signing in with a deploy key gives `Actor::DeployKey` (`cove_core::DeployKeyActor`: key, repository, write
flag), made only by `authenticate_deploy_fingerprint`. The decision stays in `repos/access.rs` (`level_of`): the
actor has **read** (or **write**) on the **code** unit of its own repository and nothing on any other unit or
repository, public ones included (they are "not found"). It lists nothing, manages nothing, and every other
service refuses it (`Forbidden`/`Unauthenticated` by the domain's policy); an archived repository is still
read-only for it. Events of a push carry `ActorRef::DeployKey { key }` (stored as `deploy_key` with the key id
in the token column of the audit tables). Over SSH a read-only key's push says
`this deploy key is read-only, you do not have write access to this repository`.

## Permissions and events

Users add, list and delete their own keys, administrators and `System` anyone's; a token needs `read:user`
or `write:user` (`read:admin`/`write:admin` for other users). Another user's key answers `NotFound`.
At most 100 keys per user (`limit_reached`). `Event::SshKeyAdded` / `SshKeyDeleted` (`ssh_key.added`,
`ssh_key.deleted`) are security log entries; the payload has the key id (`key_id`), the type and the
fingerprint, never anything secret (a field called `key` would be redacted by the log).

## Tests

Core: `tests/ssh_keys.rs` (fixed keys generated with `ssh-keygen`, wire-format keys for security keys),
`tests/ssh_keygen.rs` (runs `ssh-keygen` and compares fingerprints); MCP: `tests/ssh_keys_tools.rs`; web:
`ssh_keys_are_added_listed_and_deleted` in `tests/settings.rs`; store: `tests/ssh_keys.rs`. Deploy keys: core
`tests/deploy_keys.rs` (service, permissions, the actor, the SSH login), MCP `tests/deploy_keys_tools.rs`, and over
real SSH with `git` and `ferabido` `crates/cove-test/tests/git_ssh_deploy.rs`. ECDSA client keys and an offered
security key: `git_ssh.rs`.
