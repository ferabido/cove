# Reverse-proxy authentication (E04.14)

A reverse proxy in front of ferabido-cove (oauth2-proxy, Authelia, Apache with SSO, ...) authenticates the
person and names them in a request header. With the method switched on, the web interface signs that
person in. Off by default.

## Settings

| Key | Default | Meaning |
|---|---|---|
| `auth.reverse_proxy.enabled` | `false` | Switch the method on. |
| `auth.reverse_proxy.user_header` | `X-Forwarded-User` | Header with the user name. |
| `auth.reverse_proxy.email_header` | empty | Header with the e-mail address (empty: not read). |
| `auth.reverse_proxy.full_name_header` | empty | Header with the full name (empty: not read). |
| `auth.reverse_proxy.trusted_proxies` | empty | Addresses and CIDR ranges (IPv4 and IPv6) whose header is believed. |
| `auth.reverse_proxy.auto_create` | `false` | Create an account for an unknown user. |

Switching it on without `trusted_proxies`, with an unparsable entry or a bad header name stops the start
with an error naming the key. The full list with environment variables is in [config.md](../config.md).

## Who is believed

The header counts only when the **socket address of the connection** is in
`auth.reverse_proxy.trusted_proxies`. The address comes from the connection (the limits layer stores it as
`SocketPeer` before `http.trusted_proxies` replaces the client address by a forwarded one), so
`X-Forwarded-For` cannot make a client a proxy. The list is separate from `http.trusted_proxies`: believing
a client address and believing a sign-in are different amounts of trust. A request with the header from any
other address is handled as if the header were absent (logged at debug level), never trusted. IPv4-mapped
IPv6 peers (`::ffff:10.0.0.1`) match IPv4 entries. The matching is that of [proxy.rs](../../crates/ferabido-cove/src/proxy.rs) (`Cidr`).

The proxy must remove the user header from requests it receives from clients and set it itself; otherwise a
client that reaches the proxy can name anybody. Bind ferabido-cove so that only the proxy can reach it.

## What happens: a session, not a per-request user

Gitea authenticates by header on every request. ferabido-cove follows its behaviour but turns the first
request into a normal session (`cove_core::users::reverse_proxy::sign_in`):

- no session, or the session belongs to another user: a session is created like after a password sign-in
  (the previous one of the browser ends), the cookie is set on the response, the sign-in is logged;
- the session already belongs to the named user: nothing changes, no database write besides the lookup;
- the header absent: the session (if any) carries on; it is a session of this application and ends by
  sign-out, expiry or revocation. (The sign-out page ends the session, but the next request with the header
  signs in again.)

This keeps the CSRF protection, the session list and revocation working and avoids one security-log entry
per request. The user is looked up by name without regard to case on each request that carries the header,
so a header that changes the user takes effect at once.

No second factor is asked: the proxy has authenticated the person. (If the instance requires two-factor
authentication for everybody, the session layer still sends users without one to the security settings;
turn the requirement off or enrol them.)

## Accounts

- A disabled account, and one waiting for approval, is refused: the response is `403`.
- An unknown name is refused (the request stays anonymous) unless `auto_create` is on **and** the
  registration policy (E04.6) is not `closed`. Policy `open` creates an active account and signs it in;
  `approval` creates a disabled account that waits for an administrator (the request gets `403`, as above).
- The optional e-mail domain allow-list applies. Without an e-mail header the address is made up
  (`<name>@reverse-proxy.invalid`, unverified); a non-empty allow-list then refuses the creation.
- The account has no password and is never an administrator. The name must pass the usual name rules; an
  unusable header value is refused.
- Existing accounts are not changed by the headers (no e-mail or name sync).

## Security log

| Kind | Outcome | When |
|---|---|---|
| `auth.sign_in` (`method=reverse_proxy`) | ok | A session was started through the proxy. |
| `auth.reverse_proxy_account_created` | ok | An account was created (`pending_approval` detail). |
| `auth.reverse_proxy_refused` | failed | Refused; `reason`: `disabled`, `unknown_user`, `registration_closed`, `email_not_allowed`, `invalid_name`, `invalid_identity`. |

## Where it does not apply

Only the pages behind the session layer (`cove_auth_web::AuthWeb::protect`: the web UI, the sign-in pages
and the OAuth authorization page of a browser) read the header. **Git over HTTP, SSH, the MCP endpoint, the
OAuth token endpoints and the REST API ignore it.** Those clients authenticate with tokens or keys, and
trusting a header there would give every program that reaches the proxy an identity without a credential
that can be revoked or limited in scope. A browser-less client behind the proxy uses an access token.

## Code

- `cove-core::users::reverse_proxy`: the rules (lookup, creation, session, log). Tests in
  `crates/cove-core/src/tests/reverse_proxy.rs`.
- `cove-auth-web::ReverseProxyAuth` and the session layer: ask the implementation for an identity, start
  the session, set the cookie.
- `ferabido-cove::reverse_proxy::HeaderAuth`: the trusted-address check and the header names from the settings.
  End-to-end tests in `crates/ferabido-cove/tests/reverse_proxy.rs`.
