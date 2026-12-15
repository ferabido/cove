# Authentication sources

E04.15 (the framework and its administration) and E04.12 (OpenID Connect and OAuth2 sign-in). LDAP (E04.13) and
SMTP (E04.16) plug into the same framework; section "Extension points" lists exactly what they implement.

Code: `crates/cove-core/src/auth_sources/` (service), `crates/cove-store/src/auth_sources.rs` (SQL),
`cove-auth-web/src/external.rs` (the sign-in routes), `cove-web/src/pages/auth_sources.rs` (admin and settings
pages), `cove-mcp/src/tools/auth_sources.rs`, `rgit-cove/src/admin/` (`admin auth ...`), `rgit-cove/src/external_http.rs`
(the HTTP client), `cove-test/src/oidc_provider.rs` (the in-process provider of the tests).

## Model

| Table | Meaning |
|---|---|
| `auth_sources` (0055) | id, `kind` (`oidc`, `ldap`, `smtp`), `name` (unique without regard to case), `position`, `enabled`, `config` (JSON of the kind's `SourceConfig` variant, secrets sealed), last test (`tested_at`, `test_ok`, `test_message`) |
| `external_identities` (0055) | one external account: `(source_id, subject)` unique, the `user_id` it is linked to, the login name and e-mail the source reported last, `last_sign_in_at`. Deleted with the source or the user |
| `external_login_states` (0056) | one started OpenID Connect flow: SHA-256 of the `state` and of the browser binding, `nonce`, PKCE `code_verifier`, purpose (`sign_in`/`link`), the linking user, the local `redirect_to`, expiry (10 minutes). A callback takes the row with `DELETE ... RETURNING`: it works once |

Migrations 0057 and 0058 are unused.

The settings of a source are a tagged enum (`SourceConfig`, tag `kind`), serialised as JSON. Secrets are the members
named by `SourceKind::secret_fields()` (`client_secret`, `bind_password`, `password`); the service views
(`AuthSource`) never contain them, only `<name>_set` flags.

## The instance key and sealed secrets

No mechanism for instance secrets existed (the OpenID Connect signing keys and TOTP secrets of earlier
milestones are stored as they are, protected by the database file's permissions alone). The framework adds the
first: `auth.secret_key` in `meta`, 32 random bytes (base64url), created on first use by `secrets::instance_key`.
`secrets::seal` encrypts a value with AES-256-GCM (ring) as `enc:v1:<base64url(nonce || ciphertext || tag)>`
with a fixed associated data string; `open` reverses it. Anyone who can read the database can read the key, so
this protects secrets in backups of single tables, in exports and in logs, not against theft of the whole
database file. Making the key needs the single writer: call `instance_key(ctx)` *before* `ctx.write(...)`.

## Outgoing HTTP

`cove-core` has no HTTP client. It defines the trait `ExternalHttp` (`send(HttpRequest) -> HttpResponse`) and the
wiring (`CtxBuilder::external_http`, `StartOptions::external_http`) supplies it; `rgit-cove` uses `ReqwestHttp`
(reqwest with rustls, pure Rust, no child process, no redirects, no proxy, 2 MiB cap, timeouts). Without a client,
testing a source and signing in fail with `conflict no_http_client`.

Identity providers are very often inside the network (Keycloak, Authentik, a company IdP), so **internal
addresses are allowed by default**. The setting `auth.block_internal_addresses` (config key, default `false`)
makes the client refuse everything but `https` and addresses that resolve to public IPs (loopback, private,
link-local and unspecified addresses are refused, also after DNS resolution), like the fetcher of client metadata
documents does.

## OpenID Connect and OAuth2

Providers (`Provider`): `generic` (issuer by discovery), `github`, `gitlab`, `google`, `microsoft` (tenant),
`keycloak` (realm URL as issuer), `authentik`, `oauth2` (three endpoints entered by hand). Presets fill endpoints,
scopes and claim names (`OidcConfig::resolve`); every endpoint can be overridden (the tests do it for GitHub).
GitHub and plain OAuth2 have no ID token: the profile comes from the user API (GitHub: `/user` and
`/user/emails`, the primary verified address).

Flow (`auth_sources::oidc`):

1. `GET /user/oauth2/{id}?redirect_to=...` -> `begin_external_login`: state, nonce, PKCE verifier and browser
   binding are random; the database keeps only hashes of state and binding. The browser gets the binding in an
   `HttpOnly` cookie (`__Host-cove_ext`, ten minutes) and a redirect to the provider with `state`, `nonce`,
   `code_challenge` (S256), scope `openid profile email` plus the preset's.
2. `GET /user/oauth2/{id}/callback` -> `complete_external_login`: the state is taken (once), checked for expiry and
   against the browser binding; the code is exchanged (client secret in the body, or `Authorization: Basic` when
   discovery lists only `client_secret_basic`); the ID token is verified: `RS256` or `ES256` only (`none`, `HS*` and
   everything else are refused), key by `kid` from the JWKS (cached 10 minutes, refetched at most every 30 seconds
   for an unknown `kid`), `iss` (Microsoft's `{tenantid}` template accepted), `aud`/`azp`, `exp`, `iat`, `nbf` (120
   s leeway), `nonce`, `sub`. Missing profile claims are filled from the userinfo endpoint (`sub` must match).
   Every failure is `Unauthenticated` for the user (cause in the log and the security log, `step=external`).
3. `finish_sign_in`: the identity `(source, sub)` exists -> that account signs in; else `register` (below).
4. Linking: `POST /user/oauth2/{id}/link` (CSRF-protected, signed in) starts the same flow with purpose `link`; the
   callback must come back in the session of the user who started it. Unlinking refuses with
   `conflict last_sign_in_method` when it is the last way to sign in (no usable password, no passkey, no other
   identity).

Registration (`identity::register`): only with `auto_register` on and the registration policy (E04.6) not `closed`;
the e-mail allow-list of E04.6 applies; policy `approval` creates a disabled, pending account (page says so).
The provider's address must be verified (`require_verified_email`, default on). **An existing account with the
same e-mail is never linked automatically** (`conflict email_taken`): the person signs in the usual way and links
in the settings; automatic linking by address would let a provider that does not verify addresses take over
accounts. The user name is the provider's preferred name made valid, with a number appended when taken.

After the identity transaction (`sync_account`): `required_group` (refuses with `group_required`), the **admin
flag** follows `admin_group` when one is set (never removes the last administrator), **group mappings**
`group -> organization/team` add and remove the person in the *mapped* teams only (other teams are left alone), and
with `sync_avatar` the picture URL of the provider is fetched (1 MiB cap, best effort) at every sign-in.

External sign-in skips the local second factor (the provider's job). The instance option `require_two_factor`
(E04.8) is **not** waived for external users yet (open point).

## Local passwords switched off

Instance setting `auth.local_passwords_disabled` (`UpdateInstanceSettings::local_passwords_disabled`, MCP
`set_local_password_policy`, CLI `admin auth local-passwords off|on`, admin page). While on, `users::authenticate`
answers `Unauthenticated` for everybody who is not a site administrator (web sign-in and git over HTTP alike).
**Site administrators keep their passwords as a fallback**, so a broken provider cannot lock everybody out; the
sign-in page then shows only the source buttons and a link "administrator sign-in" to `/user/login?local=1`.
Switching off needs at least one enabled source; the last enabled source cannot be disabled or deleted while
passwords are off (`conflict last_sign_in_method`). Passkeys are not affected.

## Interfaces

| Interface | What |
|---|---|
| Service | `list/get/create/update/set_enabled/reorder/delete/test_auth_source`, `list_sign_in_sources`, `list_my_identities`, `list_identities`, `unlink_identity`, `begin_external_login/link`, `complete_external_login`; administrators (and `System`) only, except the sign-in list and a user's own identities |
| MCP (`admin` toolset) | `list_auth_sources`, `create_auth_source`, `update_auth_source`, `delete_auth_source` (`confirm` = name), `reorder_auth_sources`, `test_auth_source`, `set_local_password_policy`; (`users`) `list_linked_accounts`, `unlink_linked_account` |
| CLI | `rgit-cove admin auth list|show|add oidc|set|enable|disable|order|test|remove|local-passwords`; the client secret only through `--client-secret-file` or `--client-secret-stdin` |
| Web | `/-/admin/auth` (there was no administration area, so the pages start one), `/user/settings/linked`, buttons on `/user/login`, `/user/oauth2/{id}[/callback|/link]` |

A test connection never raises for a source that does not work: the result (`ok`, `message`) is stored with the
source and returned.

## Extension points for LDAP (E04.13) and SMTP (E04.16)

Both are *password sources*: `SourceKind::is_password_based()` is true. `sessions::begin_sign_in` asks the local
accounts first; when that ends in `Unauthenticated` it calls `auth_sources::password_sign_in`, which tries the
enabled password sources in order. To add a kind:

1. `config.rs`: replace the placeholder `LdapConfig {}` / `SmtpConfig {}` by the real settings struct. Secret
   members must be listed in `SourceKind::secret_fields()` (already `bind_password` for LDAP, `password` for SMTP;
   adjust the names when needed). Embed `SignInPolicy` with `#[serde(flatten)] pub policy: SignInPolicy` to get
   automatic registration, group mappings, the admin group and the required group for free, and return it from
   `SourceConfig::sign_in_policy`.
2. `SourceConfig::validate`: the arm of the kind now validates (today it returns `kind: not_implemented`, which is
   why such sources cannot be created yet). `from_settings`/`create_auth_source`/`update_auth_source` need no change:
   the patch semantics, sealing of secret members and the views work for any kind.
3. `password.rs`, `verify_password_source`: add the match arm. It receives the decrypted config (`load_config`)
   and returns `Ok(Some(ExternalProfile))` when the directory/server accepts the credentials, `Ok(None)` when not
   (also when unreachable: log the cause, never the password). `ExternalProfile::subject` must be stable (LDAP:
   the unique id attribute; SMTP: the lowercase address). `username`, `email`, `email_verified` (a directory entry
   or a working mailbox may count as verified), `display_name`, `groups` feed the shared pipeline.
4. `test.rs`, `test_connection`: replace the "not implemented" arm by the real check (LDAP: connect and bind with
   the service account; SMTP: connect, `EHLO`, `STARTTLS` as configured).
5. Network access: LDAP and SMTP are not HTTP. They bring their own connector trait next to `ExternalHttp`
   (`CtxBuilder`, `StartOptions`, a field in `Ctx::Inner`) and honour `auth.block_internal_addresses` the same way.
6. Everything else is shared: `finish_sign_in` finds or creates the account, links the identity (the `kind` of the
   source shows in the linked accounts list), applies the policy, groups and admin flag; the admin interfaces list
   the source with its `kind` (add the kind to the CLI `auth add` subcommands, the MCP create/update input and the
   admin form).
