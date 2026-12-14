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
be a user key or a deploy key, once, and a second add is `Conflict` with `key_taken` whoever tries. E05.7
adds its own columns (read-only flag) and functions; `find_user_key` and `authenticate` ignore deploy rows.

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

## Permissions and events

Users add, list and delete their own keys, administrators and `System` anyone's; a token needs `read:user`
or `write:user` (`read:admin`/`write:admin` for other users). Another user's key answers `NotFound`.
At most 100 keys per user (`limit_reached`). `Event::SshKeyAdded` / `SshKeyDeleted` (`ssh_key.added`,
`ssh_key.deleted`) are security log entries; the payload has the key id (`key_id`), the type and the
fingerprint, never anything secret (a field called `key` would be redacted by the log).

## Tests

Core: `tests/ssh_keys.rs` (fixed keys generated with `ssh-keygen`, wire-format keys for security keys),
`tests/ssh_keygen.rs` (runs `ssh-keygen` and compares fingerprints); MCP: `tests/ssh_keys_tools.rs`; web:
`ssh_keys_are_added_listed_and_deleted` in `tests/settings.rs`; store: `tests/ssh_keys.rs`.
