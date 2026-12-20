# Service layer conventions

`cove-core` holds every business rule of ferabido-cove ([ADR 0003](../adr/0003-functions-first-mcp-first.md)).
A capability is a plain async function in `cove-core`: it takes the context, an actor and typed input, and
returns typed output or a typed error. The interfaces (`cove-mcp`, `cove-transport`, later `cove-web` and
`cove-api`, and the command line) only translate between their format and these functions.

```rust
pub async fn create_user(ctx: &Ctx, actor: &Actor, input: CreateUser) -> Result<User, Error>;
pub async fn list_users(ctx: &Ctx, actor: &Actor, query: UserQuery, page: PageRequest)
    -> Result<Page<UserSummary>, Error>;
```

These two are the sample command and query; they live in `crates/cove-core/src/users/mod.rs`.

## Where things live

| Layer | Crate | Holds |
|---|---|---|
| Interfaces | `cove-mcp`, `cove-transport`, `cove-auth-web`, `cove-web`, `cove-api`, the CLI in `ferabido-cove` | parsing input, calling a service, rendering its output or error; no SQL, no ferabido, no permission decision |
| Functions | `cove-core` | services, `Actor`, permission helpers, validation, events, `Ctx` |
| Foundations | `cove-store` (the only crate with SQL), `cove-git` (the only crate with ferabido), `cove-jobs`, `cove-markup` (a leaf: text and content ids in, HTML out, no workspace dependency) | query functions, git operations, the job queue, highlighting and Markdown |

The rule test `crates/cove-test/tests/architecture.rs` enforces it in CI:

- interface crates depend among the workspace crates on `cove-core` only (their tests may also use
  `cove-test`), and never on `sqlx`, `cove-store`, `cove-git` or ferabido;
- the sources of the interface crates (`src/**/*.rs`, `build.rs`) contain no path into `sqlx`,
  `cove_store`, `cove_git` or `ferabido` and no SQL statement in a string (comments do not count);
- the sources of `cove-core` contain no path into ferabido: services call the typed operations of `cove-git`
  (`RepoStorage`), whose closure-taking executor calls are private to `cove-git`;
- each rule is also run on a planted violation, so a rule that matches nothing fails.

`cove-core` re-exports what interfaces need from below (`UserId`, `TokenId`, `RepoId`, `Id`, `Timestamp`).
When an interface needs something new from a foundation, it gets it through a service or a re-export, never
through a dependency.

## The context: `Ctx`

`Ctx` holds the store, the repository storage, the event bus, the clock, the instance parameters and the
run-time instance settings the services need. It is built once at start by the wiring
(`crates/ferabido-cove/src/app.rs`, `Instance::start`) and is cheap to clone:

```rust
let ctx = Ctx::builder(store)
    .repositories(RepoStorage::new(git, data_dir.repos_dir(), data_dir.trash_dir()))
    .base_url(base_url) // `base_url` of the settings, or derived from the bound HTTP address
    .events(event_bus())
    .build()
    .await?;
```

- A running `Instance` exposes it as `instance.ctx()`; the harness as `server.services()`.
- Services read the time from `ctx.now()` (tests pass a `ManualClock` to the builder).
- Without `.repositories(..)` the builder puts repositories next to the database (`repos/`, `trash/`) with
  a default executor; without `.base_url(..)` clone URLs start with `http://localhost:3000`.
- `build` loads the instance settings (`cove_core::instance`: `require_sign_in`, `repository_trash_days`)
  from the `meta` table; services read them from memory, `update_instance_settings` (administrators and
  `System`) writes both.
- The store is visible to `cove-core` only (`pub(crate)`): an interface holding a `Ctx` still has no way to
  the database.

## Who acts: `Actor`

| Variant | Who | Made by |
|---|---|---|
| `Actor::Anonymous` | nobody signed in | anyone |
| `Actor::User(UserActor)` | a signed-in user: id, administrator flag | `cove-core`, when a password or session is checked |
| `Actor::Token(TokenActor)` | a user through an access token: user id, administrator flag, token id, scopes, optional repository restriction, read-only flag | `cove-core`, when a token is resolved |
| `Actor::System` | the server itself (jobs, hooks) and local administration on the machine (the CLI) | the wiring and the CLI only |

The fields of `UserActor` and `TokenActor` are private and their constructors `pub(crate)`: an interface
cannot claim more rights than a service gave it. `actor.reference()` gives the `ActorRef` recorded in
events.

### Token scopes

`Scopes` uses Gitea's names, so the REST API can reuse them: `all`, and `read:` or `write:` with
`activitypub`, `admin`, `issue`, `misc`, `notification`, `organization`, `package`, `repository`, `user`.
`write:x` implies `read:x`; `all` is write access to everything. The text form is Gitea's comma-separated
list, normalized (`Scopes::parse`, `Display`, serde as a string). A read-only token never writes, whatever
its scopes; a repository restriction limits it to the listed repositories (every other one, public or private,
answers it "not found"). A token is restricted when its
`restricted` flag says so (not when it has rows): `create_token` refuses a restriction to a repository that
does not exist or that the token's owner may not read (`Invalid` on `repositories`,
`codes::UNKNOWN_REPOSITORY`, the same for both), deleting a repository removes it from every restriction,
and a restricted token left with no repository admits nothing.

Services enforce the token's part through `actor.require_scope(Scope::..)`, `actor.may_access_repository(id)`
and `actor.is_read_only()`. Tokens are created, listed and revoked by `cove_core::tokens`
(`create_token` returns the value once in a `TokenSecret`; `authenticate_token(ctx, value)` resolves a
presented value to `Actor::Token`). Only a SHA-256 hash and an 8-character lookup prefix are stored, and the
value is never logged.

The first administrator of an instance gets an access token `bootstrap` with the scope `all`, created in the
same transaction (`users::bootstrap_admin`, `System` only, refused with `admin_exists` once an active
administrator exists; `users::create_admin` does the same for the first administrator and creates further
administrators without a token). `users::admin_exists` says whether the bootstrap is over.

## Browser sessions

`cove_core::sessions` (E03.16) signs users in on web pages. `sign_in(ctx, actor, SignIn)` checks the
password through `users::authenticate`, always creates a new session with a new random 256-bit value
(`SessionSecret`, 43 base64url characters, returned once) and ends the session the browser presented
before (`SignIn::previous`), so a planted value is never upgraded (session fixation). The table
`sessions` (migration 0020) keeps only the SHA-256 hash of the value. `authenticate_session(ctx, value)`
resolves a value to `ActiveSession { session, actor }`: a session ends `SESSION_LIFETIME` (30 days) after
the sign-in or after `SESSION_IDLE` (7 days) without use, a disabled user's sessions stop at once, and the
administrator flag is read on every request. `sign_out`, `revoke_session` (one, own or as administrator),
`revoke_sessions` (all of a user) and `purge_ended_sessions` (`System`, for a job) end sessions.

Failed sign-ins are throttled in memory per account (lowercase login, known or not) and per client
address (IPv6 by /64): 5 and 20 free failures, then blocks doubling from 2 seconds to 15 minutes,
forgotten an hour after the last failure (`sessions::throttle`); a blocked sign-in is `RateLimited`
without checking the password. CSRF tokens are derived from the session value (or, before the sign-in,
from a random `CsrfSeed`): `csrf_token(binding)`, `csrf_valid(binding, presented)`.

The HTTP side is the interface crate `cove-auth-web`, which the web UI builds on (the architecture test
lets interfaces depend on it): `AuthWeb::protect(routes)` puts the session layer in front of routes
(session cookie `__Host-cove_session`, seed cookie `__Host-cove_csrf`, the CSRF check on every unsafe
method, `Sec-Fetch-Site: cross-site` refused), the extractors `Viewer`, `SignedInUser` and `CsrfToken` give
handlers the actor and the token, and `AuthWeb::router()` serves the built-in pages `/user/login`,
`/user/logout` and `/user/consent` (plain forms, English and German, no script). The consent page asks
a `ConsentHandler` what to show and where to go after the decision; the built-in one is the OAuth server
below. The cookie rules for plain HTTP are in the crate documentation.

## Repository features, limits and the system (E05.22, E14.11 to E14.14)

- **Features** (`repos::features`): `get_repository_features` / `update_repository_features` switch the units
  (issues, pull requests, releases, wiki), the template flag and (instance administrators only) the size limit.
  The unit switches are part of the access decision (`repos::access`, `Subject`): a unit that is off answers
  `NotFound` to everyone from every service; its pages and tools are absent. Migration 0089.
- **Limits** (`limits`, instance settings `max_repositories_per_user`, `max_repository_size_mb`,
  `max_push_file_size_mb`, `max_upload_size_mb`; 0 = none): `create_repository` refuses with
  `conflict(limit_reached)` for ordinary users at their limit (administrators and `System` are exempt), the push
  hook enforces sizes (`docs/dev/git.md`), uploads (the avatar) use `limits::upload_limit_bytes`.
- **System** (`system`): `get_system_overview` (version, uptime, counts, storage), `list_scheduled_tasks` and
  `run_scheduled_task` (makes the task due; the scheduler queues it), `recent_log_entries` (a ring of 500 entries
  filled by the binary's `tracing` layer, `LogBuffer::global`), `list_fixed_settings` (the configuration with its
  source, given to the context with `CtxBuilder::fixed_settings`). Administrators and `System` only.

## Two-factor authentication

`cove_core::twofa` (E04.8, E04.9, migrations 0028 and 0029) adds a second step to signing in. A user has a
second factor when a TOTP secret is confirmed (`user_totp`) or a WebAuthn credential is registered
(`webauthn_credentials`): `has_second_factor(ctx, user)`. Then
`sessions::begin_sign_in(ctx, actor, SignIn)` answers `SignInStep::SecondFactor(PendingSignIn)` instead of
creating a session (the one-step `sessions::sign_in` answers `Conflict(second_factor_required)`), and
`sessions::complete_second_factor(ctx, token, SecondFactorAnswer, client, previous)` creates the session
after a TOTP code, a recovery code or a WebAuthn assertion was accepted. The pending sign-in
(`second_factor_challenges`, SHA-256 of a random cookie value, 5 minutes, 5 wrong answers) is the
"pending second factor" state; no session exists before it ends well, so everything behind a session,
the OAuth authorization endpoint included, needs the second factor. Wrong answers count in the account's sign-in throttle
(key `2fa:<user>`) and a successful password step does not clear it, so a stolen password does not allow
guessing codes. `sessions::sign_in_with_passkey` signs in with a discoverable credential alone.

- **TOTP**: RFC 6238 (HMAC-SHA1 through `ring`, 6 digits, 30 s, secret of 20 random bytes stored in the
  database like the OIDC keys), one step early or late accepted, each step once (`last_step`, replay protection).
  `begin_totp`, `pending_totp`, `confirm_totp` (returns ten `RecoveryCodes`, shown once, stored as SHA-256
  hashes, single use), `disable_totp` (password and a code or recovery code), `regenerate_recovery_codes`
  (password). The QR code is rendered by `cove-web` (crate `qrcode`, inline SVG; the CSP forbids inline script).
- **WebAuthn**: `begin_credential_registration` / `finish_credential_registration` (a passkey: resident key and
  user verification required; a security key: a second factor), `begin_passkey_sign_in`,
  `begin_second_factor_webauthn`, `list_credentials`, `rename_credential`, `delete_credential` (password).
  The relying party is the host of the instance base URL. Ceremonies are single-use challenges
  (`webauthn_ceremonies`, 5 minutes). `webauthn-rs` needs OpenSSL, so the verification is ours (`twofa/webauthn.rs`,
  `twofa/cbor.rs`): clientDataJSON, relying-party hash, flags, signature counter and the signature (`ring`: ES256,
  EdDSA, RS256); attestation is not checked (`attestation: "none"`).
- **Policy**: `InstanceSettings::require_two_factor` (MCP tool `set_two_factor_policy`, toolset `admin`);
  `enrolment_required(ctx, user, kind)`; `two_factor_external` (E04.17, see
  [auth-sources.md](auth-sources.md)) decides whether both apply to sign-ins through authentication sources. The session layer of `cove-auth-web` then lets users without a second factor
  reach only `/user/settings/security`, sign-out and the sign-in paths.
- **Git over HTTP**: the transport asks `password_allowed_for_git(ctx, actor, user)`; with a second factor the
  password does not open git (an access token does).
- `reset_two_factor` (administrators, lost device) removes every second factor of a user.

## OAuth 2.1 authorization server

`cove_core::oauth` (E03.14, E03.17) lets MCP clients and other programs obtain access tokens for a user.
The tokens are ordinary rows of `access_tokens` (column `oauth_grant_id` links them to a grant), so the MCP
endpoint and every interface accept them with the same scope and repository checks as tokens made by hand;
`list_tokens` leaves them out because the user manages them as grants.

Model (migrations 0024 and 0025): an **application** (`oauth_applications`: public or confidential, owned by
a user, an organization or the instance, exact `oauth_redirect_uris`, the secret stored as a SHA-256 hash),
a **grant** (`oauth_grants`: user, application, scopes, optional `oauth_grant_repositories`), pending
**authorization requests** (waiting for consent, 10 minutes), **codes** (60 seconds, single use) and
**refresh tokens** (30 days, rotated on every use). Every secret is stored as a hash only. Access tokens
last one hour.

Service functions (all take an `Actor`): `begin_authorization`, `pending_authorization`,
`decide_authorization` (the user in a browser session), `issue_tokens` (the token endpoint),
`revoke` (RFC 7009), `authorization_server_metadata`; `create_application`, `list_applications`,
`get_application`, `update_application`, `rotate_application_secret`, `delete_application`;
`list_grants`, `get_grant`, `revoke_grant`. Permissions are in `oauth/policy.rs`: users manage their
applications and grants, organization owners their organization's, administrators the instance's and
anyone's.

Security properties, all with tests (`crates/cove-core/src/tests/oauth.rs`, `crates/cove-auth-web/tests/oauth.rs`):

- PKCE `S256` is required for every client; `plain` and a missing challenge are refused; a wrong verifier,
  client or redirect address burns the code.
- Redirect URIs are registered per application and matched exactly (loopback IP literals may differ in
  the port, RFC 8252). An unknown client or address gets an error page, never a redirect; other errors
  redirect to the registered address with `state` and `iss` (RFC 9207).
- A second use of a code revokes the grant made from it, with all its tokens. A rotated refresh token used
  again revokes the grant. A refresh may narrow the scopes, never widen them.
- Consent is bound to the user who started the request, single use, and protected by the CSRF check of the
  session layer. `scope` is required; administration scopes only for administrators. `resource`
  (RFC 8707) must name this instance.
- Revoking a grant, or deleting its application, deletes its tokens in the same transaction.

The HTTP side lives in `cove-auth-web` on Gitea's paths: `GET /login/oauth/authorize` (behind the session
layer, leads to `/user/consent`), `POST /login/oauth/access_token` and `POST /login/oauth/revoke` (no
cookies, no CSRF: client authentication by HTTP Basic or `client_secret` in the body, CORS open without
credentials), and `GET /.well-known/oauth-authorization-server` (RFC 8414). The MCP resource metadata names
the instance as `authorization_servers`. Restricting a grant to repositories uses the extra authorization
parameter `repository=owner/name` (repeatable); the consent page lists them.

### MCP authorization (E03.15, migration 0026)

What the MCP authorization specification (revision 2025-11-25) asks of a protected server and its
authorization server, with tests in `crates/cove-core/src/tests/mcp_oauth.rs`,
`crates/cove-auth-web/tests/mcp_oauth.rs` and `crates/ferabido-cove/src/client_metadata.rs`:

- **Discovery.** An unauthorized request to `/mcp` is answered `401` with `WWW-Authenticate: Bearer
  resource_metadata="<base>/.well-known/oauth-protected-resource"` (RFC 9728; the document is also served at
  `.../oauth-protected-resource/mcp`). It names the resource `<base>/mcp` and the instance as authorization
  server, whose metadata (RFC 8414, `authorization_server_metadata_for`) adds `registration_endpoint` while
  dynamic registration is on and `client_id_metadata_document_supported` while the server can fetch
  documents.
- **Resource indicators (RFC 8707).** `resource` may name the base URL or `<base>/mcp` (`oauth::mcp_resource`,
  `canonical_resource`), anything else is `invalid_target`. The resource of the authorization request
  travels with the request and the code to the grant; the access tokens of the grant carry it as their
  audience (`access_tokens.audience`, `oauth_grants.audience`), a refresh keeps it and cannot change it. A
  token request naming another resource than the authorization request burns the code. Every interface
  checks the audience: `tokens::authenticate_token` serves the base URL, `authenticate_token_for(ctx,
  value, audience)` another resource (the MCP endpoint passes `mcp_resource`); a token bound to another
  resource is `Unauthenticated` (`401 invalid_token` at `/mcp`). A token without audience (made by hand, or
  from a request that named no resource) works everywhere.
- **Scope step-up.** A `tools/call` by a valid token that lacks the scope of the tool is answered `403` with
  `WWW-Authenticate: Bearer error="insufficient_scope", scope="<token's scopes and the missing one>",
  resource_metadata="..."` (`cove_mcp::auth::scope_step_up`, in the guard of `http.rs`). The client authorizes
  again with that scope; each authorization is a new grant. Read-only tokens (hand-made only) and calls
  that fail inside a service for other reasons keep their ordinary error.
- **Client ID Metadata Documents** (`oauth/clients.rs`). A `client_id` that is an HTTPS URL is fetched
  through the `ClientMetadataFetcher` of the context (`Ctx::builder().client_metadata_fetcher`; the
  server wires `ferabido_cove::client_metadata::SafeFetcher`). The document must be a JSON object of at most
  16 KiB whose `client_id` is its own URL, with 1 to 10 redirect URIs that pass the usual check, no secret
  and `token_endpoint_auth_method` absent or `none`. The client becomes an application of kind `metadata`
  (owned by the instance, listed nowhere, named `<client_name> (<host of the URL>)` on the consent page);
  the document is used for the response's `max-age` clamped to 5 minutes to 24 hours (default one hour),
  then fetched again; a failing fetch fails closed (`invalid_client`). `SafeFetcher` is the SSRF
  protection: HTTPS only, IP literals and every address a name resolves to must be public
  (`is_public_ip`: no loopback, private, link-local, CGNAT, multicast, documentation, reserved, IPv4-mapped
  or NAT64/6to4 forms of those), the connection goes to the checked addresses only, no redirects at all,
  no proxy, 5 s timeout, size and content type checked while streaming.
- **Dynamic client registration** (RFC 7591, `POST /login/oauth/register`, `oauth::register_client`).
  Public clients only (`token_endpoint_auth_method` none), redirect URIs `https` or `http` to a loopback
  address, grant types `authorization_code` and `refresh_token`. The instance setting
  `oauth_dynamic_registration` (default on; `UpdateInstanceSettings`) switches it off: the endpoint then
  answers `403 access_denied` and the metadata omits `registration_endpoint`. Rate limit in memory: 10 per
  address (IPv6 by /64) and 100 for the instance per hour, at most 10,000 registered clients
  (`429 temporarily_unavailable`).
- **Expiry.** Self-registered clients (`oauth_applications.kind` `registered` or `metadata`) record when
  they last took part in a flow; one unused for 30 days is deleted with its grants and tokens
  (`oauth::purge_unused_clients`, also run when a client registers or a document client appears).

## OpenID Connect

`cove_core::oauth::oidc` (E04.4, migration 0027) lets third-party applications such as CI servers sign users
in. It rides on the authorization code flow: the scopes `openid`, `profile`, `email` and `groups`
(`IdentityScopes`) are asked for in `scope`, next to the API scopes or alone (the access token then opens
nothing but userinfo). They are stored with the request, the code and the grant (`identity_scopes`, plus the
`nonce` and the `auth_time` of the user's sign-in). With `openid` the token response carries an `id_token`.

- **Discovery** `GET /.well-known/openid-configuration` (also with the issuer's path inserted): the RFC 8414
  metadata plus `jwks_uri`, `userinfo_endpoint`, `subject_types_supported`, `claims_supported` and
  `id_token_signing_alg_values_supported`. Key set: `GET /login/oauth/keys`. Userinfo:
  `GET`/`POST /login/oauth/userinfo` with `Authorization: Bearer`.
- **ID tokens** are signed with ES256 (ECDSA P-256 via `ring`, key stored as PKCS#8; RS256 is missing: `ring`
  cannot generate RSA keys and the `rsa` crate has RUSTSEC-2023-0071, see docs/concept/11). Claims: `iss`, `sub` (user id as text),
  `aud` (client id), `exp`, `iat`, `auth_time`, `nonce`, `at_hash`; by scope `name`, `preferred_username`,
  `picture`, `profile`, `updated_at` / `email`, `email_verified` / `groups` (`org` and `org:team` of the
  team memberships). A refresh issues a new ID token without `nonce`; it cannot narrow the identity scopes.
- **Keys** are generated on first use and stored in `oidc_keys` (the instance has no secret to encrypt them
  with; they are as protected as the database file). One is active; `rotate_signing_key` (administrators; MCP
  tools `list_oidc_signing_keys` and `rotate_oidc_signing_key` in the `admin` toolset) retires it, and a
  retired key stays in the key set for seven days so tokens signed with it still verify. The `kid` is the RFC
  7638 thumbprint. Private keys are in no response, error or debug print (tested).
- Userinfo answers `401 invalid_token` for an unknown, expired or revoked token and `403 insufficient_scope`
  when the token's grant lacks `openid` (and for tokens made by hand).

Tests: `crates/cove-core/src/tests/oidc.rs` (verifies ID tokens with `ring`, a different implementation from
the one that signs), `crates/cove-auth-web/tests/oauth.rs`, `crates/cove-mcp/tests/oidc_tools.rs`.

## Permissions: one helper per domain

Each domain has one module that decides who may do what, for example `users/policy.rs` and
`repos/access.rs`. Its module documentation has the table of actions and who may do them. Services call
it first and never look at an actor's scopes or flags themselves:

```rust
policy::manage(actor)?;                       // Unauthenticated for Anonymous, Forbidden otherwise
policy::read(actor)?;
let private = policy::sees_private(actor, user_id);
```

- The helper combines the user's own rights (administrator, owner, member) with the token's part
  (`actor.require_scope(scope)`, `actor.may_access_repository(repo)`, `actor.is_read_only()`).
- Private things answer `Error::NotFound` to those who may not see them, never `Forbidden`.
- Anonymous actors get `Unauthenticated` where signing in could help, `NotFound` for private things.
- Fields only some actors may see are an `Option` in the output (`User::private`), filled by the helper's
  decision.

Repositories go one step further (E05.3, E05.4). The model is in the module documentation of
`repos/access.rs`: a level (`RepoAccess`: read < write < admin) from ownership, administration, a
collaborator `Role`, teams (per unit) and the `Visibility` (`public`, `internal` for signed-in users,
`private`), capabilities per `Unit` (code, issues, pull requests, releases, wiki, settings) from one
table (`RepoAccess::allows`), a token's scopes per unit, and archived repositories read-only. Services
decide through an `access::Resolver` made per call:

```rust
let mut resolver = access::Resolver::new(ctx, actor);
let row = resolver.load(Db::Reader(ctx.store()), &repo).await?;   // the row and the actor's grants, one query
let granted = resolver.authorize(Db::Reader(ctx.store()), row, Wanted::SETTINGS).await?;
```

- `authorize` is the only way to an `Authorized` value, and the output of every repository service is
  built from one, so a service cannot hand out a repository it did not check.
- The grants (collaborator role) are read with the row and kept for the rest of the call, never across
  calls; a command uses `Db::Tx(uow.tx())` so it sees its own changes.
- Lists and discovery searches filter in SQL with `resolver.listing()` and read the grants with the rows
  (`viewer`, `resolver.remember(row)`); tests compare that filter with the check for every kind of
  actor, visibility and role.
- Collaborators (`cove_core::collaborators`: add, set role, remove, list, leave) are repository settings:
  their services decide through the same resolver (`Wanted::SETTINGS`, `Wanted::read(Unit::Settings)`
  for the list).
- A source scan in `crates/cove-core/src/tests/repos_access.rs` proves that every public function of
  `repos/mod.rs`, `repos/settings.rs` and `collaborators/mod.rs` calls into `access`, and classifies each
  by what it does on an archived repository.
- Organizations (E05.10, `cove_core::orgs`, decided in `orgs/policy.rs`) own repositories too: their
  owners are admins of them (`Grants::org_owner`), and an organization the actor may not see hides its
  repositories (`Subject::visibility_for`). The owner model is in [database.md](database.md).
- Teams (E05.11, E05.12, `cove_core::teams`, decided in `teams/policy.rs`) give their members a level
  per unit on the repositories they cover (`Grants::teams`, read with the row like every grant); owners
  manage teams and members; ending a membership runs the cleanup steps of `teams::CleanupStep` in the
  same transaction and publishes `OrganizationMemberRemoved`.
- Transfers (`repos/transfer.rs`) need `Authorized::owns` (owning user, organization owners,
  administrators, `System`) besides `Wanted::SETTINGS`; accepting needs `access::create` for the new owner.
  A scan in `crates/cove-core/src/tests/transfers.rs` proves every public function calls into `access`.
- Issues (E10.1, `cove_core::issues`, decided in `issues/policy.rs`) authorize the repository for
  reading the unit of the issue's kind (`Wanted::read(Unit::Issues)`; pull requests from M13), then ask
  the policy: any signed-in reader opens issues and comments, authors and writers change content and
  state. A unit switched off (`repositories.issues_enabled`) is `NotFound` in `decide` for everyone. A
  scan in `crates/cove-core/src/tests/issues.rs` proves every public function calls into `access`.
- Dependencies, time tracking, bulk actions and the issue settings (E10.17 to E10.19,
  `issues/dependencies.rs`, `time_tracking.rs`, `bulk.rs`, `settings.rs`; migrations 0042 and 0043) load issues
  with the same `load_issue`/`read_issue` and ask `policy::organize` (writers) or `policy::participate`
  (trackers: writers, or every reader with `TimeTrackers::Readers`). A dependency needs a writer on both
  issues; the other issue of a link is `NotFound` unless readable, and related issues the actor cannot read are
  counted, not shown (they still block closing). The per-repository settings live in `issue_repo_settings`
  (a repository without a row has the defaults: closing blocked by open blockers, time tracking on, writers
  only). A bulk change calls the services of the single changes per issue, so each part has its own check; its
  result lists one outcome per issue.
- Projects (E21.1, `cove_core::projects`, decided in `projects/access.rs`; migrations 0044 to 0046): the
  owner (repository, organization, user) is checked once per call by `owner_access`/`open`; repository
  projects reuse `issues::policy::organize`, organization projects ask the owners and the teams with write
  access to issues, user projects only that user. Cards of organization and user projects are filtered by
  the visibility of the issue lists. The board API, versions and ordering are described in
  [projects.md](projects.md).
- `cove_test::access_matrix` checks one table of personas, credentials and visibilities, for repositories
  of a user, a public and a private organization, over every transport ([testing.md](testing.md)).

## A command

A command checks permission, validates, changes state in one transaction and publishes its events after
the commit. Abridged from `create_user`:

```rust
pub async fn create_user(ctx: &Ctx, actor: &Actor, input: CreateUser) -> Result<User, Error> {
    // 1. Permission, before anything about the input is revealed.
    policy::manage(actor)?;

    // 2. Validation: every field, all errors at once.
    let mut v = Validation::new();
    v.check("name", rules::check_name(&input.name));
    v.check("email", rules::check_email(&input.email));
    v.finish()?;

    // 3. One unit of work: a write transaction plus the events it publishes.
    let mut uow = ctx.write(actor).await?;
    let taken = store::taken(uow.tx(), &lower_name, &lower_email, None).await?;
    if taken.name {
        return Err(Error::conflict(codes::NAME_TAKEN)); // dropping `uow` rolls back
    }
    let id = store::insert(uow.tx(), &NewUser { /* ..., */ now: uow.now() }).await?;
    uow.publish(Event::UserCreated(UserCreated::new(id, &input.name)));

    // 4. Commit; the events are delivered after it.
    uow.commit().await?;

    // 5. Typed output, as this actor may see it.
    user_from_row(row, actor)
}
```

- `ctx.write(actor)` starts the unit of work (`UnitOfWork`, `pub(crate)`): `uow.tx()` is the `WriteTx` for
  the query functions of `cove-store`, `uow.now()` the command's time for every timestamp it writes, and
  `uow.publish(event)` records an event. Returning early drops it: the transaction rolls back and the
  events are discarded.
- Check uniqueness inside the transaction (writers are serialized, so check-then-insert is safe) to answer
  a precise conflict code; the unique index stays the backstop (`StoreError::Conflict` →
  `codes::ALREADY_EXISTS`).
- Keep the transaction short: no git work and no network while it is open. Git work happens before (on the
  blocking pool of `cove-git`) or after.

## A query

A query checks permission and returns bounded data with a cursor. Abridged from `list_users`:

```rust
pub async fn list_users(ctx: &Ctx, actor: &Actor, query: UserQuery, page: PageRequest)
    -> Result<Page<UserSummary>, Error>
{
    policy::read(actor)?;
    let after: Option<String> = page.cursor.as_ref().map(|c| c.decode(USERS_LIST)).transpose()?;
    let limit = page.limit();
    let rows = store::list(ctx.store().reader(), &ListUsers { after: after.as_deref(), limit: limit + 1, .. })
        .await?;
    // ... map the rows to items as the actor may see them ...
    Ok(Page::from_probe(rows, limit, |(key, _)| Cursor::encode(USERS_LIST, key), |(_, item)| item))
}
```

- One query on `ctx.store().reader()` when one read is enough; `ctx.store().read()` for several reads that
  must agree.
- Fetch `limit + 1` rows: the extra row only says there is a next page (`Page::from_probe`).
- Filter by permission in SQL where the list mixes visible and invisible things, so a page is never short
  because of hidden rows.

## Errors

`Error` holds codes, not texts. `error.code()` is the stable code of the kind; the details are data.

| Variant | `code()` | Meaning |
|---|---|---|
| `NotFound` | `not_found` | does not exist, or the actor may not know it exists |
| `Forbidden` | `forbidden` | the actor may see it but not do this |
| `Unauthenticated` | `unauthenticated` | needs a signed-in actor, or the credentials were refused |
| `Conflict { code }` | `conflict` | contradicts the current state; `code` from `codes` (`name_taken`, ...) |
| `Invalid { fields }` | `invalid` | every invalid field as `FieldError { field, code }` (`required`, `too_long`, `invalid`, ...) |
| `DeadlineExceeded` | `deadline_exceeded` | the call ran out of time (the request's deadline or the service's own limit); its library work was cancelled |
| `RateLimited { retry_after }` | `rate_limited` | too many attempts |
| `Internal` | `internal` | a fault of the server; the cause was logged where it happened |

- All detail codes are constants in `cove_core::codes`, one place for the translations of the interfaces.
  A released code is never renamed.
- `From<StoreError>`: `NotFound` → `NotFound`, `Conflict` → `Conflict { already_exists }`, `ForeignKey` →
  `Conflict { reference_conflict }`, everything else is logged and becomes `Internal`.
- `Display` is for logs. Interfaces render their own text from the code and data (English and German on
  the web).

## Deadlines

An interface that limits the time of a request runs the service call inside
`cove_core::deadline::with_deadline(deadline, call)` (the MCP server does, with its per-call timeout).
Services pass `library_deadline(OWN_LIMIT)` to their library calls: the earlier of their own limit and the
request's deadline. When it passes, the library call is cancelled through its `Cancel` token and the service
answers `DeadlineExceeded`; a command rolls back. Work that undoes a failed commit keeps its own limit.
Dropping a service future (a cancelled request) cancels its running library call as well.

## Pagination

Every list query takes a `PageRequest { cursor, limit }` and returns `Page<T> { items, next_cursor }`.

- `limit`: 50 when not given, at most 100 (larger values are lowered, 0 is raised to 1).
- The cursor is opaque, URL-safe text: the list's name and the sort key of the last item
  (`Cursor::encode`/`decode`). A cursor of another list, or a damaged one, is `Invalid` on `cursor`.
- Keyset pagination only (`WHERE key > $after ORDER BY key LIMIT $n`): no `OFFSET`, no count of an
  unbounded set. The sort key must be unique (add the id when it is not).

## Events

Typed domain events (`cove_core::Event`, first `UserCreated`) are published by commands through their unit
of work and delivered after the commit by the in-process `EventBus` (no external broker).

- **Adding an event kind:** a variant of `Event` with a payload struct (`#[non_exhaustive]`, built by a
  `pub(crate)` constructor, so only services create events) and its `kind()` name (`repository.pushed`).
- **Subscribers** register once at start, in `event_bus()` of `crates/ferabido-cove/src/app.rs`:
  `EventBusBuilder::inline(name, handler)` runs synchronously after the commit before the command returns
  (cheap work only); `EventBusBuilder::task(name, handler)` runs on its own tokio task.
- **Durable subscribers (M06)** will run on the job workers: their jobs are enqueued inside the transaction
  in `UnitOfWork::commit`, before the commit (an outbox), so a job exists exactly when the change did.
- A subscriber's error or panic is logged with its name and the event kind; it never fails the command and
  never stops the delivery to other subscribers.
- Shutdown waits for running task subscribers (`EventBus::wait_idle`) before the store closes.

## Input and output types

- Inputs are plain structs with public fields, `Default` and `Deserialize`. Callers build them with
  `..Default::default()`, so a new optional field does not break them.
- Outputs are `Serialize` and `#[non_exhaustive]` (only `cove-core` builds them); interfaces read them.
- Ids are typed (`UserId`); times are `Timestamp` (RFC 3339 in serde).
- Secrets (passwords, tokens) are input only and never part of an output, a log line or an event. A
  password is a `users::Password`: its `Debug` prints `Password(***)`, it has no `Display` and no
  `Serialize`.
- Slow work (password hashing, git) runs before the unit of work starts, never while it holds the writer.

## Tests

- Unit tests of a service live in `crates/cove-core/src/tests/<domain>.rs` with `TestCtx` (a temporary
  store, a `ManualClock` at a fixed time, optionally an `EventBus` that records). Test the permission matrix
  of the helper, each validation code, each conflict code, events and the query budget
  (`cove_store::count_queries`).
- Interface tests create state through `server.services()` with `Actor::System` and assert through the
  interface (docs/dev/testing.md).

## Checklist for a new service

1. Input and output types; the error codes it can return in its doc comment.
2. A permission helper function in the domain's policy module (with its row in the table).
3. Validation with `Validation`, codes from `codes`.
4. Command: `ctx.write(actor)`, query functions in `cove-store`, `publish`, `commit`. Query: one reader,
   `limit + 1`, `Page::from_probe`.
5. Unit tests in `cove-core`, then the MCP tool (`cove-mcp`), then the page and the REST endpoint when the
   issue has them.
