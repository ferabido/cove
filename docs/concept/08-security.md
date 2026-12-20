# 08 – Security

## Model

Every request acts as an `Actor`: a user (session or OAuth grant), a token with scopes and restrictions,
anonymous, or the system. Every service function takes the actor and decides through one permission
resolver. Interfaces cannot bypass it because they have no other way to reach data
([02](02-architecture.md)). A generated authorization matrix (anonymous, outsider, reader, writer,
administrator against every service, tool, route and transport) runs in CI from M17 on and is completed
in M49.

## Defaults

| Topic | Default |
|---|---|
| Registration | closed |
| Private objects | answer "not found" to those without access |
| Passwords | Argon2id, minimum length, offline check against common passwords |
| Tokens and secrets | stored as hashes, shown once, never logged; scopes, expiry, repository restriction, read-only flag |
| Sessions | server-side (only a hash of the value stored), `__Host-` cookie with `Secure`, `HttpOnly`, `SameSite=Lax` (over plain HTTP on a name other than `localhost` without prefix and `Secure`, with a warning at start), a new value on every sign-in, idle and absolute expiry, CSRF token bound to the session on every unsafe request, rotation on privilege change |
| Web | strict content security policy without inline script, HSTS, user content sandboxed, raw files served with `nosniff` and a sandboxing policy, sanitized Markdown and SVG |
| Outgoing requests (webhooks, imports, mirrors) | internal addresses refused unless allowed |
| Sign-in, tokens, git | failed attempts throttled; full rate limiting in M31 |
| SSH | built-in server, public keys only, modern algorithms, no shell |
| Paths | repository paths never derive from user input; references and paths are validated by the library |
| Dependencies | cargo-deny for advisories and licenses in every CI run; `unsafe_code = forbid` in the workspace |

## Local administration

`ferabido-cove admin ...` (users, access tokens) acts as `Actor::System`, like `gitea admin`: the operating
system user who can open the data directory owns the instance anyway (its database, keys and
repositories). On a stopped instance the command opens the data directory itself, taking the instance
lock. On a running one it sends the operation over the control socket `<data>/control.sock`, which the
server creates at start and removes at shutdown:

- the socket lies in the data directory (mode 0700) and has mode 0600;
- the server accepts a connection only when the peer's uid (its socket credentials) equals the owner of
  the socket file, that is the user the server runs as;
- the protocol is a closed set of admin operations, one JSON request and one JSON answer per line,
  versioned (`crates/ferabido-cove/src/control.rs`), not a generic call interface;
- passwords are never command line arguments (`--password-file`, `--password-stdin`, or generated and
  printed once); token values are printed once.

`ferabido-cove mcp --local` (E03.6) gives the same operating system user an MCP session as `Actor::System`.
On a running instance the request `{"v":1,"op":"mcp_session"}` turns a control socket connection into
that session: the server answers once and then carries MCP's stdio framing on the connection until either
side closes it. This is a session of the instance's MCP server with its closed set of tools, not a
generic call interface, and the trust model is unchanged: whoever can reach the socket (or open the data
directory, on a stopped instance) is the administrator, because that user owns the database, the keys
and the repositories anyway. The stdio bridge `ferabido-cove mcp --url` is no local administration: it acts
with an access token read from a file (never an argument or a `COVE_*` variable), sends it only to the
given URL (no redirects) and warns when it would travel unencrypted to another machine.

## The agent interface

MCP makes agents first-class users. That adds risks a classic forge does not have.

| Risk | Measure |
|---|---|
| Prompt injection through content: an issue text, a file or a commit message tells the agent what to do | Content is returned in delimited data fields, never inside tool descriptions or instructions; the server's instructions tell clients to treat it as data; destructive tools need explicit confirmation |
| Over-broad access | Scoped tokens, read-only tokens, tokens restricted to repositories; scopes decide which tools exist for a connection; the default toolsets are small |
| Confused deputy and token misuse | OAuth 2.1 with PKCE, resource indicators and audience checks; the server never forwards a client's token to another service |
| Silent destructive actions | Confirmation argument or elicitation; grace periods for deletions; every tool call in the audit trail with actor and token |
| Data leaving through a tool result | Results respect the actor's permissions exactly like pages do; secrets (webhook secrets, tokens, action secrets) are write-only |
| Resource exhaustion | Result budgets, time budgets with cancellation, rate limits per token |
| Cross-site requests to a local server | Origin validation on the MCP endpoint, no credentials in URLs |

## Rate limits, security log and headers (M31)

- **Rate limits** (`rate_limit.*`, E20.1): a GCRA limiter in memory per client address (IPv6 per /64), per
  account (sign-in backoff, exponential) and per token, by class of endpoint (auth, OAuth, MCP, API, git).
  Over the limit the answer is 429 with `Retry-After` and `RateLimit-*` headers. Behind a reverse proxy set
  `http.trusted_proxies`; only then `Forwarded` and `X-Forwarded-For` are believed (the rightmost address
  that is not a trusted proxy).
- **Security log** (E20.2): `security_events`, written in the transaction of the change; the recorded event
  names are listed in the module documentation of `cove_core::security_log`. Views for the user (own),
  organization owners and administrators as pages and MCP tools. Retention is `audit_retention_days`; the
  periodic task (`maintenance.interval_secs`) purges it.
- **Headers and user content** (E20.3): the web UI sets a strict content security policy
  (`frame-ancestors 'none'`, `base-uri 'none'`, `form-action 'self'`); every other response gets a
  restrictive one, `nosniff`, `Referrer-Policy`, COOP and CORP. HSTS is sent when `base_url` is `https://`
  (`security.hsts_*`). Cookies are `HttpOnly`, `SameSite=Lax`, and `Secure` with the `__Host-` prefix over
  HTTPS. Content users wrote (raw HTML, SVG) is served under `/-/user-content/` through
  `cove_web::security::user_content_response` with `Content-Security-Policy: sandbox`; with
  `security.user_content_host` only that host serves it, without cookies. Tests walk the route list of the
  web UI for missing CSRF protection and try hostile redirect targets.

## Later milestones

Two-factor authentication, passkeys (M31); external
authentication (M39); signature verification and instance signing (M40); threat model review, fuzzing and
the checklist review against OWASP ASVS level 2 (M49).

## Secrets in this repository

None. Tests generate their keys. Tokens for CI or releases live in GitHub's secret store.
