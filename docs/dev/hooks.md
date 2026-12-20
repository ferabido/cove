# Webhooks and commit statuses

Milestone M16 (E12.1 to E12.4). Services: `cove-core/src/hooks/` and `cove-core/src/statuses/`; SQL:
`cove-store/src/webhooks.rs` and `statuses.rs` (migrations 0084 and 0085); MCP tools (toolset `hooks`): `cove-mcp/src/tools/hooks.rs`.

## Hooks

A hook belongs to a repository, to an organization (all repositories it owns) or to the instance. It has a
URL, a content type (`json`, or `form` with the JSON in the field `payload`), an optional secret, an
optional `Authorization` header value, the selected events, an optional branch filter and an active flag.
The secret and the header value are sealed with the instance key (`auth_sources::secrets`, AES-256-GCM)
and never shown again; the API only says `has_secret` and `has_authorization_header`.

Permissions: repository hooks need repository administration (token scope `write:repository`);
organization hooks need an owner of the organization (`write:organization`); instance hooks need an
administrator (`write:admin`). A hook is never reachable through another scope.

### Events

Names are Gitea's. Groups: `issues` (with `issue_assign`, `issue_label`, `issue_milestone`,
`issue_comment`), `pull_request` (with the other pull request events), `pull_request_review`; `*` selects
everything. Not sent, because the feature does not exist: `fork`, `wiki`. The `package` event (E23.4) is sent for `package.created` and `package.deleted` of packages linked to a repository, in the shape of Gitea's `PackagePayload`. The `release` event (E12.7) is sent for `release.published`, `release.updated` and `release.deleted` in the shape of Gitea's `ReleasePayload`; drafts send nothing. Release notifications for the inbox are not made yet (the inbox is bound to issue threads). The names
are accepted anyway so that Gitea integrations can create their hooks.

| Feed kind | Hook event |
|---|---|
| `repository.pushed` | `push`; `create` when a ref is new; `delete` when it is gone |
| `repository.created`, `.deleted`, `.transferred`, `.updated` with a rename | `repository` |
| `issue.*` of an issue | `issues`, `issue_assign`, `issue_label`, `issue_milestone`, `issue_comment` |
| `issue.*` of a pull request | `pull_request`, `pull_request_assign`, `_label`, `_milestone`, `pull_request_comment` |
| `pull_request.head_moved`, `.merged` | `pull_request_sync`, `pull_request` (action `closed`, merged) |
| `pull_review.submitted` | `pull_request_review_approved`, `_rejected`, `_comment` |
| `pull_review.requested` | `pull_request_review_request` |
| `commit_status.changed` | `status` |

The branch filter is a glob (`*`, `?`) over the branch name (`refs/heads/` removed); for pull request
events it is matched against the base branch. Tags and events without a branch pass every filter.

### Pipeline

1. `UnitOfWork::commit` calls `hooks::outbox` inside the transaction: it writes the feed entry
   (`event_feed`, see `event-feed.md`) and, when an active hook may apply (answered by the same insert),
   queues the job `hooks.dispatch {seq}` (unique per entry).
2. `run_dispatch_job` builds the payloads of the entry (`payload.rs`, from the current state, as the system
   actor), and inserts one `webhook_deliveries` row per matching hook and payload plus a `hooks.deliver`
   job. The pair (hook, entry, index) is unique, so a repeated dispatch makes no second delivery.
3. `run_deliver_job` sends one attempt through the `WebhookSender` of the context, records request and
   response (the `Authorization` value is stored as `******`), and answers the job system: a network
   error, a timeout, `5xx`, `429` and `408` are retryable, so the job backoff (`jobs.backoff_*`) applies;
   other statuses, refused addresses and a missing sender are final. The last attempt marks the delivery
   `failed`. The attempts of one delivery share the delivery id.
4. The last 200 deliveries per hook are kept. `redeliver` makes a new delivery with the same payload;
   `test_hook` queues a push-shaped sample (the default branch of the repository, no commits).

### Headers and signatures

As Gitea sends them: `X-Gitea-Delivery`, `X-Gitea-Event` (the family, for example `issues` for
`issue_label`), `X-Gitea-Event-Type` (the exact name), `X-Gitea-Hook-Installation-Target-Type`, the same
with the prefixes `X-Gogs-` and `X-GitHub-`; `X-Gitea-Signature` and `X-Gogs-Signature` carry the
hexadecimal HMAC-SHA256 of the body, `X-Hub-Signature-256` is `sha256=<hex>` and `X-Hub-Signature` is
`sha1=<hex>` (for old receivers). Without a secret the signatures are empty.

### Payloads

Built as JSON with the field names of Gitea's structs. Deviations: e-mail addresses are empty;
`changes.from` of an edited issue is absent; commits carry empty `added`, `removed` and `modified`;
`verification` is `null`; at most 20 commits are listed, `total_commits` is their number.

### Protection against internal addresses (SSRF)

The sender (`ferabido-cove/src/webhook_sender.rs`) refuses a target that is, or resolves to, a loopback,
private, link-local or otherwise non-public address, unless its host is in `webhooks.allowed_hosts`. It
resolves the name itself, checks every address and connects to exactly those (no second lookup), follows
no redirect and uses no proxy. Creating or changing a hook refuses address literals and `localhost` up front
(`url: not_allowed`); a name is checked at delivery, as a permanent failure. Settings: `webhooks.allowed_hosts`,
`webhooks.timeout_secs`, `webhooks.max_attempts` (`docs/config.md`).

## Commit statuses

Context, state (`pending`, `running`, `success`, `failure`, `error`, `warning`, `skipped`), link and
description per (repository, commit, context); reporting the same context again updates the row. At most
200 contexts per commit. The combined state: any `failure`, `error` or `warning` gives `failure`; otherwise
`success` when there is at least one status and all are `success` or `skipped`; otherwise `pending`.
`statuses::combined_status_of_commit` and `combined_states_of_commits` are the functions for the merge box
(M23) and branch protection (M17); they do no permission check, the caller has authorized the repository.
The combined state is part of the data of a commit (`get_commit`, field `status`), of each branch
(`list_branches`) and of a pull request (`get_pull_request`: `checks` with the state and up to 20 contexts):
one extra query per page, absent while nothing was reported. A change publishes `Event::CommitStatusChanged` (feed kind `commit_status.changed`, hook event `status`).

## Tests

`cove-core/src/tests/hooks.rs` (management, permissions, selection, signatures, retries, redelivery, history
limit, payload keys), `tests/statuses.rs`, and `cove-test/tests/webhooks.rs` (a local receiver: signature,
retry after failures, a private address refused). Delivery uses a fake `WebhookSender` in the core tests.

## Body formats (E12.8)

A hook has a `format` (column `webhooks.format`, migration 0170): `gitea` (default, the payload described
above), or a chat and service format: `slack`, `discord`, `msteams`, `telegram`, `matrix`, `feishu`,
`dingtalk`, `wechatwork`, `packagist`. The delivery stores Gitea's payload; `hooks::formats::render`
converts it when the delivery is sent (a pure function, unit tests assert the shape of every format).
Chat formats are always sent as JSON whatever the content type says. Matrix is sent with `PUT` and the
delivery uuid appended as transaction id when the URL ends in `/send/m.room.message`; the access token goes
into the hook's Authorization header (`Bearer ...`). Packagist takes pushes only (other events make no
delivery). Telegram takes the chat in the URL query (`...sendMessage?chat_id=...`). Not done: Slack
`channel` override, Feishu/DingTalk request signing. REST: `type` of `POST .../hooks` selects the format.
