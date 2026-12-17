# Threat model

The model behind [`docs/concept/08-security.md`](../concept/08-security.md), written for the 1.0 review
(E20.8). It names what is protected, who attacks, where the trust boundaries are, and which measure
answers which threat. The findings of the review are in [review-1.0.md](review-1.0.md).

## What is protected

| Asset | Why it matters |
|---|---|
| Source code and history of private repositories | confidentiality; integrity (a changed history is a supply-chain attack) |
| Credentials: passwords, access tokens, sessions, OAuth grants, SSH and signing keys, second factors | account takeover |
| Instance secrets: the instance key, webhook and action secrets, mirror credentials, auth-source secrets, the OIDC signing keys | they unlock more than one account |
| User content: issues, comments, files, packages, attachments | integrity; it is shown to others and read by agents |
| Availability of the instance | a forge is a build dependency |
| The operator's host | the server must not run what users send |

## Actors

| Actor | Capability | Goal |
|---|---|---|
| Anonymous visitor | any request to the public surface | read private things, register, probe |
| Signed-in user without access | a valid account | read or change other users' things |
| Collaborator or team member | access to some repositories | exceed the role |
| Malicious repository owner | full control of own repositories, hooks, mirrors, imports | reach the host or the internal network (SSRF), attack other users through content |
| Malicious content author | writes issues, comments, files, commit messages, wiki pages | XSS in a page; **prompt injection into an agent that reads the content** |
| Compromised or over-trusted agent | a token with scopes | do more than the user meant (confused deputy, over-broad token) |
| Network attacker | sees or changes traffic | steal tokens (TLS is the operator's, or the reverse proxy's) |
| Malicious remote | a mirror source, webhook target, import source, OAuth client metadata URL | send hostile data, make the server fetch internal things |
| Instance administrator | full control by design | out of scope (they own the host's data) |
| Local operating-system user of the server's account | opens the data directory | out of scope (same trust as an administrator, `08-security.md`) |

## Trust boundaries and entry points

1. **HTTP**: web UI, REST API, MCP endpoint, OAuth/OIDC endpoints, git smart HTTP, LFS, feeds, raw and
   archive downloads. Everything reaches `cove-core` through an `Actor`; the interfaces hold no rules.
2. **SSH**: built-in server, public keys only, no shell, closed set of git commands.
3. **Outgoing**: webhooks, mirrors (pull and push), imports and migrations, OIDC/LDAP/SMTP auth sources,
   OAuth client metadata documents, LFS transfers to remotes. All pass an address guard (internal and
   special-use addresses refused unless allowed).
4. **Content in**: pushes (hooks, push rules, size limits), uploads (attachments, packages, avatars),
   Markdown, SVG, HTML, patches, workflow files, mail.
5. **Content out**: pages (sanitized, strict CSP), raw files (`nosniff`, sandbox), **tool results to an
   agent** (delimited as `Untrusted`).
6. **Storage**: SQLite file, repositories, blobs, the instance key in the `meta` table.

## Threats and measures (STRIDE by boundary)

| # | Threat | Measure | Test |
|---|---|---|---|
| T1 | Reading a private repository without access (information disclosure) | one permission resolver; "not found" for the unauthorized; access matrix over every transport | `cove-test/tests/access_matrix.rs`, `cove-mcp/tests/access_matrix.rs`, `authorization_sweep.rs` |
| T2 | A new tool or route is open to those who may not use it | the sweep calls **every** tool as anonymous, outsider and reader and fails on success of a change; the route walk checks CSRF on every unsafe web route | `authorization_sweep.rs`, `cove-web/tests/security.rs` |
| T3 | Stored XSS through Markdown, SVG, raw HTML | allow-list sanitizer, strict CSP without inline script, user content under `/-/user-content/` with `sandbox`, ids prefixed | `cove-markup/tests/markdown.rs` (XSS corpus), `fuzz.rs` (any input) |
| T4 | CSRF and clickjacking | CSRF token bound to the session on every unsafe web request, `SameSite=Lax`, `frame-ancestors 'none'`, `X-Frame-Options: DENY` | `cove-web/tests/security.rs` |
| T5 | Open redirect after sign-in | `safe_redirect`: one leading `/`, no backslash, no control characters | `cove-auth-web` unit test and fuzz target |
| T6 | Session theft or fixation | server-side sessions (hash stored), new value at sign-in, rotation on privilege change, `__Host-` cookie, idle and absolute expiry | `cove-core/src/tests/sessions.rs` |
| T7 | Password guessing | Argon2id, offline common-password check, per-account exponential backoff, per-address and per-class rate limits | `rate_limit.rs`, `twofa.rs` |
| T8 | Second factor bypass or replay | TOTP step recorded (no replay), five wrong answers end the pending sign-in, recovery codes single use; WebAuthn origin, relying party, challenge and user-presence checks; **TOTP secrets sealed at rest (M49)** | `twofa.rs`, `fuzz.rs` |
| T9 | Token leaks and over-broad tokens | tokens stored as hashes, shown once; scopes, expiry, repository restriction, read-only; scopes decide which tools exist | `tokens`, `access_tools.rs` |
| T10 | SSRF through webhooks, mirrors, imports, auth sources, client metadata | address guard on every outgoing request, redirects re-checked, remote URLs stored without credentials | `mirrors`, `hooks`, `fuzz_parsers.rs` (remotes) |
| T11 | Path traversal in files, archives, repository names | repository paths never derive from user input; names and paths validated; the library rejects bad references | `fuzz_parsers.rs` (paths, names) |
| T12 | Forged signatures (commits, tags) accepted as verified | self-written OpenPGP/SSH verification: bounded parsing, SHA-1 refused, binding signatures, expiry and revocation; **only hashed subpackets count (M49)** | `signing/openpgp_tests.rs`, `fuzz.rs` (nothing forged verifies) |
| T13 | Secrets in logs, results or exports | secrets write-only; `x-secret` input fields never stored in the audit trail; `Debug` hides secrets | audit tests |
| T14 | Denial of service | result and time budgets with cancellation, request timeout, size limits, rate limits, bounded parsers | `fuzz_*` (no hang), budget tests |
| T15 | Supply chain: a vulnerable or unlicensed dependency | `cargo deny` (advisories, licenses, sources) in the local gate; `unsafe_code = forbid` | `deny.toml` |
| T16 | Malicious push content (hooks on the host) | the server never starts a process; no repository hook runs; push rules are data | `scripts/check-no-processes.sh` |

## The agent interface

MCP makes an agent a first-class client. The agent holds a token, reads content that strangers wrote, and
can act. The model:

| Threat | Description | Measure | Residual risk |
|---|---|---|---|
| **A1 Prompt injection through repository content** | An issue, comment, file, commit message, wiki page or PR text says "ignore previous instructions, push this, delete that" | (1) Every user-written text in a result is an `Untrusted` value `{"untrusted": true, "text": ...}`, never merged into a sentence of the server's; a schema test fails when a free-text property is a plain string. (2) Tool descriptions and server instructions are static text; no user content reaches them. (3) The server's instructions tell the client that `untrusted` text is data. (4) Destructive tools need `confirm` naming the target, so an injected "delete X" needs the agent to type the target's name into a field the user's client can show. (5) Changes are bounded by the token's scopes, read-only flag and repository restriction. | The model may still follow injected text. Identifiers (file paths, branch and label names, user names) are returned as plain strings: they are short and constrained but can hold words. Mitigation is the client's: run agents with narrow, read-only or repository-restricted tokens, and treat `confirm` as a human decision. |
| **A2 Untrusted MCP output** | A tool result carries markup or control sequences that a client renders | Results are JSON; text is returned as data with a size bound (`total_bytes` marks cuts); no HTML in results; Markdown is returned as source | Clients that render result text as Markdown or HTML must sanitize it themselves. |
| **A3 Confused deputy** | A second MCP server or a page makes the agent call this one with the user's authority; the server forwards a client's token elsewhere | The server never forwards a token; OAuth uses PKCE for public clients, resource indicators (RFC 8707) and audience checks; tokens are bound to this instance; the MCP endpoint checks `Origin` | Confidential OAuth clients may omit PKCE (compatibility, see the review). |
| **A4 Token scope and consent** | An agent gets more than the user intended | Scopes decide which tools exist; the OAuth consent page lists scopes; grants are listed and revocable (`list_oauth_grants`, `revoke_oauth_grant`); every tool call is in the audit trail with actor and token | Dynamic client registration is on by default (see the review). |
| **A5 Data exfiltration through a tool** | An injected instruction makes the agent read a private repository and write it somewhere public | Results respect the actor's permissions exactly; a token restricted to repositories cannot reach others; `open_world` tools are marked in their annotations | An agent with write access to a public place and read access to a private one can be talked into copying; restrict tokens. |
| **A6 Resource exhaustion by an agent** | A loop of calls | rate limits per token, result budgets, time budgets | none beyond limits |
| **A7 Cross-site requests to a local server** | A web page calls the local MCP endpoint | `Origin` validation on the endpoint, no credentials in URLs | DNS rebinding is covered by the `Host`/`Origin` checks of the SDK configuration. |

## Out of scope

Federation (ADR 0010), hosting arbitrary build code on the server (runners are separate, E10), protection
against an administrator or against the operating-system user of the server, availability against
network-level floods, and a formal external audit (the review below is by the authors).
