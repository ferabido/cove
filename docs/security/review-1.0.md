# Security review for 1.0 (E20.8)

Scope: the code of ferabido-cove at the end of milestone M49. Method: the [threat model](threat-model.md);
reading of the self-written security-relevant code (WebAuthn, OpenPGP verification, OAuth flow, TOTP,
redirects); a generated authorization sweep over every MCP tool; fuzz targets over the parsers and
input surfaces ([fuzz/README.md](../../fuzz/README.md)); live inspection of response headers;
`cargo deny check` (advisories, bans, licenses, sources: clean, no ignored advisory); a checklist review
against OWASP ASVS 4.0 level 2. It was done by the authors, not by an external party.

## Result in one line

Two findings of medium severity and two of low severity were fixed in code, each with a test. No finding
above low severity is open. Four risks are accepted or left to the operator and listed below.

## Findings fixed

| # | Severity | Finding | Fix | Test |
|---|---|---|---|---|
| F1 | Medium | **OpenPGP: security-relevant subpackets were read from the unhashed area** of a signature. The unhashed area is not covered by the signature, so a party who could alter a stored or transmitted signature could add a creation time, an expiry, key flags or a revocation reason that the hashed area lacked (for example choose the time at which an expired or revoked key counts as valid). | Only the issuer hints are read from the unhashed area; times, expiry, key flags and the revocation reason count only when hashed (RFC 4880 5.2.3.2). | `signing/openpgp.rs` `subpacket_tests`; fuzz target `openpgp` |
| F2 | Medium | **TOTP secrets were stored unsealed** (known). A copy of the database file, a backup or an export gave the second factor of every user. | Sealed with the instance key (AES-256-GCM, purpose-bound, `enc:v1:`), like the secrets of authentication sources. Rows from before the change keep working and are sealed at their next successful use. | `tests/twofa.rs` `the_totp_secret_is_sealed_at_rest`, `a_secret_from_before_sealing_still_works_and_is_sealed_on_use` |
| F3 | Low | The failure text of a webhook delivery (`get_hook_delivery`, `list_hook_deliveries`) was returned as plain text although it can carry text of the receiving server: an injection path to an agent. | The field is an `Untrusted` value. A schema test now fails for any free-text result field that is a plain string. | `cove-mcp/tests/surface_review.rs` `free_text_in_results_is_delimited_as_untrusted` |
| F4 | Low | Five MCP tools destroyed content or a link without the confirmation every other delete tool asks for (`delete_release`, `delete_release_asset`, `delete_package`, `delete_lfs_object`, `unlink_linked_account`). With prompt injection in mind a destructive call must name its target. | They take `confirm`. A lint fails for any new destructive tool without it. | `surface_review.rs`; the tools' own tests |

Also hardened without a finding: TOTP step arithmetic saturates (found by the fuzz target with an extreme
step that cannot occur in production).

## Findings accepted or open (none above low)

| # | Severity | Item | Decision |
|---|---|---|---|
| R1 | Low | **OAuth confidential clients may omit PKCE** (known). Plain OAuth 2.0 clients such as Woodpecker and Drone send no challenge. RFC 9700 allows it for confidential clients; the code is bound to the client secret, the redirect URI and the state. | Accepted: compatibility is a product goal. Public clients always need `S256` PKCE. Operators who control all their clients can ask for a switch; none is planned for 1.0. |
| R2 | Low | **Dynamic client registration is on by default** (`oauth_dynamic_registration`, RFC 7591) because MCP clients need it. An anonymous party can register a client with a name of their choice; the consent page is the defense. | Accepted; the setting turns it off. The consent page shows the client name and the scopes asked. |
| R3 | Low | **Self-written WebAuthn and OpenPGP verification** (known). Reviewed by reading and fuzzed: bounded parsing, no panic, no acceptance in another context, nothing forged verifies. Not reviewed by a cryptographer; no attestation is checked by design (`attestation: none`). | Accepted for 1.0; an external review is recommended before the instance is offered to untrusted tenants. |
| R4 | Info | **Identifiers in tool results are plain strings** (file paths, branch, label and user names). They are short and constrained but can contain words. | Accepted and documented in the agent threat model; free text is delimited. |
| R5 | Info | **The instance key lives in the database file.** Sealing protects exports and casual reads, not an attacker with the whole file (same boundary as the OIDC signing keys). | Accepted and documented (`auth_sources/secrets.rs`). An external key source (environment, file, KMS) is a possible later change. |
| R6 | Info | Transport security (TLS) is the operator's: built-in HTTPS or a reverse proxy. HSTS is sent when `base_url` is https. | By design; documented in the operations guide. |

## Authorization matrix

The matrix has three parts, all in the test suite and all run in every local gate:

1. **Repositories** (`cove-test/src/access_matrix.rs`): a written table of persona, credential, owner
   group and visibility against read, list, update, delete and collaborator changes, checked over the
   service layer, MCP, git over HTTP and SSH (`access_matrix.rs` of `cove-test` and `cove-mcp`).
2. **Every tool** (`cove-mcp/tests/authorization_sweep.rs`): the registry is walked, so a tool added later
   is covered without anyone remembering it. Personas anonymous, outsider and reader; a success outside the
   written exceptions fails the test. The tools that succeed are listed in
   [authorization-sweep.md](../dev/authorization-sweep.md) (generated).
3. **Every web route** (`cove-web/tests/security.rs`): the route list is walked for missing CSRF
   protection, hostile redirect targets are tried.

Gap: REST routes are covered through the contract tests and the per-feature tests, not by a generated
persona walk; the REST layer calls the same services as the tools, which the sweep covers. A generated REST
walk is a candidate for 1.1.

## ASVS 4.0 level 2, chapter by chapter

"Met" means the requirements of the chapter that apply to a forge are implemented and have tests or were
checked by reading in this review; the evidence column names where.

| Chapter | Status | Evidence and notes |
|---|---|---|
| V1 Architecture, design, threat modeling | Met | ADRs, `architecture.rs` enforces the layers, [threat model](threat-model.md) |
| V2 Authentication | Met | Argon2id, offline common-password list, throttling and backoff, TOTP and WebAuthn, recovery codes, OAuth 2.1 flows; no default credentials (setup token). Gap: no NIST-style breached-password online check (offline list only) |
| V3 Session management | Met | server-side sessions, hashed, `__Host-` cookie, `HttpOnly`, `SameSite=Lax`, rotation, idle and absolute expiry, CSRF tokens |
| V4 Access control | Met | one resolver for all interfaces, deny by default, "not found" for private things, access matrix and sweep |
| V5 Validation, sanitization, encoding | Met | allow-list sanitizer, typed inputs with `deny_unknown_fields`, parameterized SQL only in `cove-store`, fuzz targets |
| V6 Stored cryptography | Met with R5 | AES-256-GCM sealing with purpose-bound AAD, SHA-256 token hashes, Argon2id, `ring` primitives; keys from the system RNG |
| V7 Error handling and logging | Met | errors are codes and structured data; security log in the transaction of the change; no secrets in logs (`Debug` hides them) |
| V8 Data protection | Met with R5 | secrets write-only, results respect permissions, `Cache-Control` and `nosniff` on content |
| V9 Communication | Operator | TLS built in or at the proxy; HSTS; outgoing requests refuse internal addresses |
| V10 Malicious code | Met | `unsafe_code = forbid`, cargo-deny, no child processes in server code, no dynamic code loading |
| V11 Business logic | Met | idempotency keys, rate limits, protection rules, limits per user and repository |
| V12 Files and resources | Met | uploads bounded and re-encoded (avatars), raw files `nosniff` and sandboxed, archives streamed, path validation fuzzed |
| V13 API and web service | Met | REST contract tests against Gitea's description, MCP schemas frozen and snapshotted, `Origin` checks |
| V14 Configuration | Met | strict headers verified on a live server, unknown settings are errors, secrets never in the repository, dependency policy in `deny.toml` |

## What to do before a wider release

- Have the WebAuthn, OpenPGP and OAuth code reviewed by someone who does this for a living (R3).
- Decide on R1 and R2 with real clients in view.
- Keep `COVE_FUZZ_SECONDS` campaigns of a few minutes per target in the release routine.
