# ADR 0010: Federation (ActivityPub) is a non-goal

Status: accepted (E17.11, 2026-12-17)

## Decision

ferabido-cove does not implement federation, neither ActivityPub nor ForgeFed, in 1.x. It is a recorded
non-goal. This ADR is revisited only when one of the conditions under "Reopen when" holds.

## Context

Gitea ships experimental ActivityPub support (federated stars and user following, behind a feature flag).
It is incomplete there and unused by most installations. Federation would make every instance a public
HTTP actor that receives signed, unauthenticated-in-the-usual-sense requests from arbitrary servers.

## Why

- Scope (ADR 0001): ferabido-cove is for a team or small organisation on one instance, operated by agents
  through MCP. Cross-instance identity, forks and pull requests across servers are not in that use.
- Security surface: inbound activities from untrusted servers need HTTP signature checks, key discovery,
  allow and block lists, abuse handling and rate limits. Every one of these is a rule that must hold on
  all interfaces (ADR 0003) and enlarges the review for 1.0.
- No stable standard: ForgeFed is a draft and Gitea's implementation is experimental; building to a
  moving target would cost more than it returns.
- Existing needs are met without it: mirrors (E06), webhooks (E12), the REST API and OAuth/OIDC login
  cover integration with other systems.

## Consequences

- No ActivityPub endpoints (`/.well-known/webfinger`, `/api/v1/activitypub/*`) exist. The REST contract
  check lists them as intentionally unsupported; clients get 404.
- No schema or setting is reserved for federation.
- Users who need cross-instance work use mirrors, remote migration (E15) and webhooks.

## Reopen when

- ForgeFed (or a successor) reaches a stable specification with at least two independent forge
  implementations interoperating, and
- there is a concrete user need that mirrors and webhooks do not cover, and
- a threat model for inbound untrusted activities has been written and reviewed.
