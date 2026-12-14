# Git over HTTP: authentication (E06.4)

Decisions live in `cove_core::git_auth`; `cove_transport::auth` parses the header and maps errors to HTTP.
The full tables (accepted credentials, refusals, throttling) are in the module documentation of
`crates/cove-core/src/git_auth.rs`.

## What a handler calls

```rust
// cove-transport: one call, the error side is the finished response.
let access = cove_transport::auth::authorize(&ctx, &headers, client_addr, RepoRef::name(owner, name), GitNeed::Fetch)
    .await?;          // GitAccess { actor, repository }
```

`GitNeed::Push` for `git-receive-pack` (needs write of the code unit). `cove_transport::auth::error_response`
and `challenge(realm)` build the responses for other cases. Authenticate before looking at the repository:
`access` does, so wrong credentials are 401 for any repository.

## Decisions

- Basic with password (refused for users with a second factor), Basic with an access token as password
  (user name empty, the placeholder `x-access-token` or `oauth2` in any case, or the owner's name or e-mail; another name is refused), Basic with the token as user
  name and an empty password, and `Bearer`.
- Audience: git is served by the instance itself, so tokens bound to no resource and OAuth tokens issued
  for the instance work; tokens bound to the MCP endpoint do not.
- Scopes: `read:repository` fetches, `write:repository` (not read-only) pushes, a repository restriction
  applies; the repository access rules (`repos/access.rs`) decide the rest.
- No credentials: public reads pass without a prompt; private, missing, `require_sign_in` and pushes answer
  401 with `WWW-Authenticate: Basic`. Valid credentials without access: 404 (private) or 403 (push to a
  readable repository).
- Failed attempts use the sign-in throttle (password: login and address; token: address) and are written to
  the security log as `auth.sign_in` with `interface = git`.
