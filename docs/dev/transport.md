# Transfers with other servers (E02.14, E18)

Everything the forge does with a remote repository (import by URL, pull mirrors, push mirrors) goes through
`cove_git::mirror`: `RepoStorage::{import_remote, install_import, discard_import, pull_remote, push_remote}`. The
rules (who may, which addresses, how often, what is stored) are in `cove_core::mirrors`, see [mirrors.md](mirrors.md).

## The connector (E02.14): the ferabido revision has it

ferabido (pinned revision, `8c374387` and later) offers what issue #268 asks for: `FetchOptions`, `PushOptions`,
`LsRemoteOptions` and `CloneOptions` take a `Connector` (`ferabido::Connector`, `ConnectRequest`, `Streams`) for `ssh://`
and scp-like URLs, plus `http_proxy` and `tls_roots` as options. `cove_git::fork` has used it since M15 to move
objects between repositories of one instance over an in-memory pipe. Mirrors use the same hook for real SSH:

- `cove_git::SshDialer` is the trait the wiring implements (`ferabido-cove`, on `russh`): `dial(&SshRequest)` opens a
  connection to the command (`git-upload-pack '<path>'`) and returns the two halves of the stream; `generate_key`
  makes the Ed25519 key pair of a push mirror. `cove-git` never links an SSH library and never runs `ssh`.
- Without a dialer an `ssh://` or scp-like URL is refused with the text "ssh remotes are not supported by this
  server". Schemes other than `http`, `https` and `ssh` (`file`, `git`, plain paths, which would start a program)
  are refused too.
- The test `cove_git::mirror_tests` fetches (import, pull) and pushes through a dialer that serves the library's
  `upload_pack` and `receive_pack` on threads behind in-memory pipes.

## What this layer guarantees

- **No redirects, no proxy.** Every handle used for a transfer sets `http.followRedirects=false` and
  `http_proxy("")`: a redirect could lead to an address the service did not check, a proxy from the environment
  would bypass the address check.
- **Credentials go to one host.** The credential callback answers only for the host of the remote's URL.
  Credentials are not part of any error text, log line or `Debug` output of this module (`RemoteAuth`,
  `SshKeyPair`, `SshRequest`, `SshAccess` print no secrets). Error texts are one line of the library's message
  (at most 300 characters); a refused login is the fixed text "the remote refused the credentials".
- **Cancellation.** Dropping the future (a cancelled MCP call, a closed request) cancels the library call at the
  next packet; the deadline does the same. An import that fails or is cancelled removes its staging directory.
- **One default branch.** An import and every pull follow the remote's `HEAD` (the symref the server advertises;
  else the branch at the same commit, `main` before `master`).

## Not covered by the library

The address check is the service's: `cove-core` resolves the host of the URL and refuses non-public addresses before
the transfer. The library resolves the name again when it connects, so a name that answers differently the second
time (DNS rebinding) is not caught for `http(s)` remotes. For `ssh` the dialer connects to the addresses it checked
itself, so there is no such window. An option for the library to take pre-resolved addresses (or a resolver
callback) would close the gap; it is reported as a wish for the ferabido team.
