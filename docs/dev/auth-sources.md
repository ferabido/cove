# Authentication sources

E04.15 (the framework and its administration), E04.12 (OpenID Connect and OAuth2 sign-in), E04.13 (LDAP and Active
Directory) and E04.16 (an SMTP server as authentication source). LDAP and SMTP are *password sources* that plug into
the framework; the sections "LDAP" and "SMTP" describe them.

Code: `crates/cove-core/src/auth_sources/` (service), `crates/cove-store/src/auth_sources.rs` (SQL),
`cove-auth-web/src/external.rs` (the sign-in routes), `cove-web/src/pages/auth_sources.rs` (admin and settings
pages), `cove-mcp/src/tools/auth_sources.rs`, `ferabido-cove/src/admin/` (`admin auth ...`), `ferabido-cove/src/external_http.rs`
(the HTTP client), `ferabido-cove/src/directory_client.rs` (the LDAP and SMTP clients), `cove-test/src/oidc_provider.rs`
and `cove-test/src/ldap_server.rs` (the in-process provider and directory of the tests).

## Model

| Table | Meaning |
|---|---|
| `auth_sources` (0055) | id, `kind` (`oidc`, `ldap`, `smtp`), `name` (unique without regard to case), `position`, `enabled`, `config` (JSON of the kind's `SourceConfig` variant, secrets sealed), last test (`tested_at`, `test_ok`, `test_message`) |
| `external_identities` (0055) | one external account: `(source_id, subject)` unique, the `user_id` it is linked to, the login name and e-mail the source reported last, `last_sign_in_at`. Deleted with the source or the user |
| `external_login_states` (0056) | one started OpenID Connect flow: SHA-256 of the `state` and of the browser binding, `nonce`, PKCE `code_verifier`, purpose (`sign_in`/`link`), the linking user, the local `redirect_to`, expiry (10 minutes). A callback takes the row with `DELETE ... RETURNING`: it works once |

| `auth_source_syncs` (0057) | per source the last synchronisation: `synced_at`, `ok`, `message` |
| `auth_sync_disabled` (0057) | `(user_id, source_id)`: accounts the synchronisation disabled, so only those are enabled again when the directory has the person back |
| `ssh_keys.auth_source_id` (0058) | the source a key was imported from (NULL: added by the person); `ON DELETE SET NULL`. Key synchronisation touches only keys with this mark |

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
wiring (`CtxBuilder::external_http`, `StartOptions::external_http`) supplies it; `ferabido-cove` uses `ReqwestHttp`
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

## Second factor for external sign-in (E04.17)

The instance setting `two_factor_external` (`UpdateInstanceSettings::two_factor_external`, MCP
`update_instance_settings`, admin settings page) decides whether a user's own second factor and
`require_two_factor` also apply to sign-ins through sources:

| Value | LDAP, SMTP (a password is checked) | OpenID Connect, OAuth2, reverse proxy |
|---|---|---|
| `password` (default) | asked | left to the provider |
| `all` | asked | asked |
| `none` | not asked | not asked |

Local passwords and passkeys always ask. A session remembers how it was started (`sessions.sign_in_kind`:
`local`, `password_source`, `provider`, `reverse_proxy`); `twofa::applies_to(ctx, kind)` is the one decision,
used by `sessions::external_step` (a user with a second factor gets a pending sign-in, answered on
`/user/login/second-factor`; the provider callback answers `ExternalLoginOutcome::SecondFactor`, the reverse-proxy
layer redirects) and by `twofa::enrolment_required(ctx, user, kind)` (enrolment of users without one).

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
| MCP (`admin` toolset) | `list_auth_sources`, `create_auth_source`, `update_auth_source`, `delete_auth_source` (`confirm` = name), `reorder_auth_sources`, `test_auth_source`, `sync_auth_source`, `set_local_password_policy` (create/update take exactly one of the objects `oidc`, `ldap`, `smtp`); (`users`) `list_linked_accounts`, `unlink_linked_account` |
| CLI | `ferabido-cove admin auth list|show|add oidc|ldap|smtp|set|set-ldap|set-smtp|enable|disable|order|test|sync|remove|local-passwords`; the client secret and the service account password only through `--client-secret-file`/`--client-secret-stdin` and `--bind-password-file`/`--bind-password-stdin` |
| Web | `/-/admin/auth` (there was no administration area, so the pages start one; `new?kind=ldap|smtp` and the "Synchronise now" button `POST /-/admin/auth/{id}/sync`), `/user/settings/linked`, buttons on `/user/login`, `/user/oauth2/{id}[/callback|/link]` |

A test connection never raises for a source that does not work: the result (`ok`, `message`) is stored with the
source and returned.

## LDAP and Active Directory (E04.13)

Code: `auth_sources/ldap.rs` (sign-in, test, synchronisation), `auth_sources/directory.rs` (the connector traits),
`ferabido-cove/src/directory_client.rs` (the `ldap3` implementation).

**Client.** `ldap3` with `tls-rustls-ring` (no native-tls, no OpenSSL; the system roots come from
`rustls-native-certs`). `cove-core` only knows the traits `LdapConnector`/`LdapSession`; tests and embedders
replace them through `StartOptions`/`CtxBuilder::ldap_connector`. Without a connector a source cannot be used
(`no_directory_client`). `auth.block_internal_addresses` is honoured: the host is resolved first and the checked
address is the one connected to.

**Settings** (`LdapConfig`): `host`, `port` (0: 389, 636 for LDAPS), `security` (`none`, `starttls` (default),
`ldaps`), `skip_verify` and `ca_certificate` (PEM, trusted besides the system roots), `mode`, `bind_dn` and
`bind_password` (sealed with the instance key, never shown), `user_base`, `user_filter`, `user_dn_template`,
`admin_filter`, `restricted_filter`, the attributes `attr_username` (uid), `attr_full_name` (cn), `attr_email`
(mail), `attr_ssh_keys`, `attr_avatar`, `attr_unique_id` (entryUUID; use objectGUID on Active Directory), the group
settings `group_base`, `group_filter`, `group_member_attribute` (member), `group_user_attribute` (dn),
`timeout_secs` (10), `sync_enabled`, `sync_interval_secs` (3600, at least 60), `sync_disable_missing` (true), and
the shared `SignInPolicy` (auto registration, `admin_group`, `required_group`, group mappings to teams,
`sync_avatar`). `%s` is the login placeholder in the three filters and the DN template.

`skip_verify` is discouraged: it removes the protection TLS gives against a man in the middle. Prefer
`ca_certificate`. `security = none` sends passwords in clear text and belongs on a trusted link only.

**Modes.**

- `bind_dn`: bind with the service account, search `user_base` with `user_filter` (the login escaped), require
  exactly one entry, bind as that entry's DN with the typed password, then bind as the service account again
  before the admin, restricted and group lookups (the person may not be allowed to read them).
- `simple`: build the DN from `user_dn_template` (the login escaped as a DN value) and bind with it; the entry is
  then read with a base search on that DN, and the user filter (if set) still has to match it. A service account
  is optional; when set it is used again for the admin, restricted and group lookups. Synchronisation needs it.

**Rules that keep it safe.**

- An empty password is refused before any network traffic (an LDAP bind with an empty password is an anonymous
  bind and succeeds).
- The login is escaped (RFC 4515 in filters, RFC 4514 in DNs); more than one hit is a refusal, never "the first".
- Only enabled sources are asked, in order; a refusal at one source goes on to the next, a directory that cannot
  be reached is logged (never with the password) and counts as a refusal.
- Linked people are found by the unique id attribute (fallback: the lowercase DN), so a renamed entry keeps its
  account. A new person is registered according to the source's policy exactly as at an OpenID provider (the
  same e-mail address as an existing account is `email_taken`, never linked automatically).
- `admin_filter`: people matching it are site administrators (the flag follows the directory at every sign-in
  and synchronisation). `restricted_filter`: people matching it are refused; Cove has no restricted accounts, so
  "restricted" means "may not sign in".
- Groups: the group entries under `group_base` that list the person (by `group_member_attribute` against
  `group_user_attribute`) give group names (the DN and the `cn`) for the shared pipeline: `required_group`,
  `admin_group` and the mappings to teams. Only teams named in a mapping are touched.
- The avatar comes from `attr_avatar` with `sync_avatar`; SSH keys from `attr_ssh_keys` (one key per value).
  Keys are marked with the source (`ssh_keys.auth_source_id`): the synchronisation adds missing ones and removes
  only marked ones the directory no longer has; keys the person added are never touched.
- 2FA of an external person is not waived: what the account has enabled still applies.

**Git over HTTP.** The directory password is accepted for Git over HTTP basic authentication (as Gitea does):
`git_auth::by_password` falls back to `auth_sources::password_sign_in` after the local check, and the 2FA rule
`password_allowed_for_git` still applies. Access tokens are the alternative for people who want a separate secret.

**Synchronisation.** The scheduled task `ldap.sync` ticks every 60 seconds (`LDAP_SYNC_TICK`); its handler calls
`auth_sources::run_due_syncs`, which runs every enabled source with `sync_enabled` whose interval has passed
(`auth_source_syncs`). `sync_auth_source` runs one source now (MCP `sync_auth_source`, CLI `auth sync`, the button
of the admin page). It reads all linked people with one service-account session and updates the attributes (name,
e-mail where free, admin flag), SSH keys, avatars and team memberships. It never creates accounts. A linked person
the directory no longer has is disabled when `sync_disable_missing` is on (recorded in `auth_sync_disabled`, so a
person who returns is enabled again, but an account an administrator disabled stays disabled). **Safety:** when
the directory returns no people at all, nobody is disabled (a wrong base or a broken filter must not lock everyone
out), and the run is reported as failed.

**Test connection** connects, binds with the service account (anonymously without one) and runs the user search
with the login replaced by `*`; it fails when the search finds no entry, and checks the group search when a group
base is set. Simple mode without a service account only connects. The result is stored with the source.

## SMTP authentication source (E04.16)

Code: `auth_sources/smtp.rs`, `cove-mail::check_login` (lettre), `ferabido-cove/src/directory_client.rs`
(`LettreSmtpAuth`). The trait is `SmtpAuthenticator`.

The login of the password form must be an e-mail address in one of `allowed_domains` (compared without regard to
case; an empty list refuses everyone, so a source names the domains it answers for). That is checked before any
network traffic: a login outside the list never reaches the server. Then Cove connects (`security`: `start_tls`
(default, refused when not offered), `tls`, `none`), authenticates with `AUTH` (PLAIN or LOGIN, whatever the server
offers) and sends nothing: a `535`/`534`/`538` answer is a refusal, anything else is an error (logged, counts as a
refusal). `skip_verify` is discouraged as for LDAP.

The account: the subject is the lowercase address; the user name is the part before `@`; when it is taken the
framework tries `name-2` to `name-9`. The address counts as verified (a working mailbox). An existing account with
the same address is not linked automatically (`email_taken`); the person links the source from the settings page
once signed in. Auto registration follows the source's switch and the instance's registration policy. Git over
HTTP works with the mailbox password as for LDAP. PAM is a non-goal.

## What the framework gives a new password kind

Both kinds are `SourceKind::is_password_based()`. `sessions::begin_sign_in` asks the local accounts first; when
that ends in `Unauthenticated` it calls `auth_sources::password_sign_in`, which tries the enabled password sources
in order. The shared pieces are `ExternalProfile` (subject, username, e-mail, verified flag, display name, groups,
admin flag, avatar, SSH keys), `identity::finish_sign_in` (find or create the account, link the identity, apply
the policy, groups and admin flag), `identity::sync_account`, the sealing of secret members, the views and the
admin interfaces. A further kind adds its settings struct (with `#[serde(flatten)] SignInPolicy`), the validation
arm, the arms in `password.rs` and `test.rs`, a connector trait in `Ctx` when it is not HTTP, and the CLI, MCP and
form fields.
