# The REST API (`cove-api`)

The REST API is the third interface, after MCP and the web UI. It follows Gitea's `/api/v1` (version
1.24.5), so that `tea`, the Gitea SDKs, Renovate and similar clients work unchanged. Like the other
interfaces it is a thin adapter: it depends on `cove-core` (and `cove-auth-web` for the session cookie),
runs no SQL, calls no ferabido function and decides no permission. Every rule, including token scopes, lives
in the services; the API maps their errors to HTTP.

## Layout

| Module | Content |
|---|---|
| `lib.rs` | `router(ctx, ApiConfig)`, `operations()` |
| `registry.rs` | The operation registry: each route is registered with Gitea's method and path template |
| `auth.rs` | Credentials, the `Caller` extractor, the 30 s deadline |
| `error.rs` | `ApiError` and the mapping from service errors |
| `paging.rs` | `PageCx`: page and limit, Link and `X-Total-Count` |
| `model.rs` | Gitea's JSON shapes (`User`, `Repository`, time rules) |
| `openapi.rs` | The generated description and the viewer |
| `routes/` | One module per area: misc, users, keys, tokens, repos, git_data, contents, collaborators (with deploy keys), orgs (members, teams), issues (comments, labels, milestones, subscriptions), pulls (reviews, review requests), hooks, statuses, protection, activity (notifications, stars, watching), social (activity feeds, heatmap, following, topics), more (E09.16: languages, issue timeline, `/user/emails`, `/settings/*`), user_surface (E09.16: admin users, cron, blocks, badges, catalogs, markup, org labels, user settings) |
| `gitea/` | The vendored description (MIT, pinned) |

To add an operation: register it in a module of `routes/` with the path template of Gitea's description
(`routes.get("/repos/{owner}/{repo}", handler)`); a unit test fails when the template is not in the
description. Then add its call to `tests/contract.rs`; that test fails when a registered operation is not
exercised.

## Authentication

| Form | Header or parameter |
|---|---|
| Token | `Authorization: token <t>`, `Authorization: Bearer <t>`, `?access_token=<t>`, `?token=<t>` |
| Basic | `Authorization: Basic` with the password, or an access token as the password (any user name) |
| Session | the web UI's cookie; `x-csrf-token` is required on unsafe methods, and `Sec-Fetch-Site: cross-site` is refused |

Credentials are checked through `git_auth::authenticate_for(.., "api", ..)`, the check the Git transport
uses, so throttling, the rules for passwords and the security log are the same (`interface=api`).
Invalid credentials give 401; they are never treated as anonymous. Scopes are enforced by the services
(`403`). `/api` is rate limited by the guard of the binary.

## Conventions

- Errors are `{"message": "...", "url": "<base>/api/swagger"}`. Mapping: not found 404, unauthenticated
  401, forbidden 403, invalid input 422 (`field: code` for each field), conflict 409, archived repository
  423, rate limited 429 with `Retry-After`, deadline 503, anything else 500. Unparsable JSON is 400.
- Times are RFC 3339 to the second; an absent time is `null`; absent text is `""`; lists are arrays.
- Pagination: `page` (from 1) and `limit` (default 30, at most 50, see `/settings/api`). The reply has
  `Link` (`next`, `last`, `first`, `prev`) and `X-Total-Count`. The services page by cursor, so page N walks
  the cursors of the pages before it (at most page 200), and the total is found by looking up to 500 items
  past the page; beyond that `X-Total-Count` and the `last` link are left out.
- The OpenAPI document is generated from the registry: Gitea's operation objects, with the definitions
  and responses they reference. It is served at `/swagger.v1.json` and `/api/v1/swagger.json`; a viewer
  without scripts is at `/api/swagger`.

## Differences from Gitea

Deliberate, and listed in `DIFFERENT` of `tests/contract.rs` (the longer ones are explained here):

- `POST /user/repos` without `private` creates a private repository (Gitea: public).
- `POST .../tags` answers 201, as Gitea's code does (its description says 200). The directory form of
  `GET .../contents/{filepath}` is an array, as in Gitea's code (its description says object).
- `GET .../git/trees/{sha}` takes a commit, branch or tag; a bare tree id is not accepted.
- `q` of `/repos/search` and `/users/search` matches the start of the name; the topic, template, archived
  and team filters are not applied.
- The author, committer and dates options of the `contents` writes are ignored; the commit is made by the
  caller. `GET /repos/{owner}/{repo}/git/blobs/{sha}` and media and archive downloads are not implemented
  (no service reads a blob by object id yet).
- `/user/tokens` is not in Gitea's description; the tokens are under `/users/{username}/tokens`
  (basic authentication), as in Gitea.

### Issues, pull requests, organizations (M28)

- An issue is created, then its labels, assignees, milestone and deadline, then closed when asked: one
  service call each, not one transaction. A failure of a later step leaves the issue as far as it got.
- Comments of an issue are read from its timeline. The repository-wide comment routes
  (`/issues/comments`, `/issues/comments/{id}`) are missing: no service finds a comment without its issue.
  Reactions, attachments, stopwatches, tracked times, dependencies and the pinned lists are missing too.
- A pull request is built from the pull service and the issue behind it. `additions`, `deletions` and
  `changed_files` are 0 (the files route has the numbers per file); `merged_by` is `null`.
  `/pulls/{index}.diff` and `.patch` are routed through `/pulls/{index}` (the router cannot name two
  parameters in one segment); both are the unified diff against the merge base, cut after 20 pages of 300
  files. `head` of a create request may be `owner:branch` for a fork of the repository.
- Merging: `Do` is `merge`, `squash`, `rebase`, `rebase-merge` (a rebase) or `fast-forward-only`. A merge
  the protection rules or the state forbid answers 405 like Gitea, a conflict or a moved head 409.
- Reviews: `POST .../reviews` starts a review, adds its line comments (`new_position` is a line of the new
  side, `old_position` of the old side) and submits it unless the event is `PENDING` or absent.
  `undismissals` is not implemented.
- Organizations: `name` is changed by `POST /orgs/{org}/rename`; `/users/{username}/orgs`, the team
  search and the organization labels and avatars are missing. A team's `permission` `owner` shows the
  owners team and cannot be given.
- Hooks: one handler set serves the repository, organization and system routes (`HookScope` reads the path).
  The secret and the authorization header are never shown. `hooks/git` (server side git hooks) is missing.
- Branch protection: Gitea's fields are mapped onto the rules of `cove_core::protection`
  (`enable_push` false is "pull request required", `enable_push_whitelist` is "restrict push" with the
  names in `push_whitelist_*`). What has no counterpart is refused with 422 when switched on, so that no
  client believes in a protection that does not exist.
- OAuth2: a confidential client may leave PKCE and `scope` out of the authorization request (plain OAuth 2.0
  clients such as Woodpecker and Drone send neither); its scope is then `read:user read:organization
  write:repository`. `/user/applications/oauth2` registers applications; a new one is public unless
  `confidential_client` is true.
- Woodpecker's Gitea driver is replayed by `tests/woodpecker.rs` (`/repositories/{id}`,
  `/users/{u}/orgs/{o}/permissions` and the other calls it makes).
- Social (E09.14): activity feeds map the activity kinds to Gitea's `op_type` (`branch_created` is `commit_repo`,
  `repository_forked` is `create_repo`, `pull_reviewed` is `approve_pull_request`); `only-performed-by` is
  ignored. `/topics/search` has `id` 0 and epoch times. Following oneself is 403; an invalid topic is 422. The
  topics of a repository are in `GET` and `PATCH /repos/{owner}/{repo}` only, not in lists.
- Notifications are read per user; `PUT` can only mark as read. `/notifications/threads/{id}` finds the
  thread in the first 5,000 of the user's notifications.

### Releases, assets and archives (E09.11)

`routes/releases.rs`: releases (list with `draft` / `pre-release`, create, get, edit, delete, `latest`,
`tags/{tag}`), their assets (list, multipart upload in the field `attachment` with the query `name`, get,
rename, delete), `GET /repos/{owner}/{repo}/archive/{ref}.zip|.tar.gz|.tar` and the files of issues and
comments (`/issues/{index}/assets`, `/issues/comments/{id}/assets`). Tags were there before.

- Drafts are visible to people who may write releases only; a draft gets its tag when published.
- Uploads stream into the object store (flat memory); an over-long file is `413`. A release asset can only
  be uploaded as a file (no `external_url`).
- `DELETE /releases/tags/{tag}` removes the release and the tag, `DELETE /releases/{id}` only the release.
- A duplicate tag or file name is `409`.

### Wiki (E17.4)

`routes/wiki.rs`: `GET /repos/{owner}/{repo}/wiki/pages`, `POST /wiki/new`, `GET`, `PATCH` and `DELETE
/wiki/page/{pageName}` and `GET /wiki/revisions/{pageName}` over `cove_core::wiki` ([wiki.md](wiki.md)).
Contents are base64 as in Gitea.

- A page name with a folder is sent as `%2F` in `{pageName}`.
- A page that exists is `400` on create (Gitea's code), a stranger `403`, an archived repository `423`.
- The list has no `last_commit`; `PATCH` with a new `title` renames the page after saving the text (two
  commits); `commit_count` counts up to 100; `count` of the revisions is the size of the page.
- `has_wiki` of a repository shows the wiki unit.

## The contract check

`cargo test -p cove-api --test contract` calls every registered operation and validates request and
response bodies against the schemas of the vendored description (`cove_test::contract`): types,
`$ref`, `required`, date-time format, and properties the schema does not declare (an invented or
misspelt field fails). A success status must be documented; error bodies must have the Gitea form.
`null` is accepted for any value. The same file keeps the progress counter in `README.md` between
`api-progress` markers: run it with `COVE_DEV_UPDATE_DOCS=1` to refresh the numbers, otherwise it fails
when they are out of date. Operations the project will never implement (ActivityPub) are counted as not
applicable; everything else missing is counted as missing until M48 classifies it.

## Client tests

`tests/clients.rs` replays the calls of `tea` and clones and pushes with git. `scripts/api-smoke.sh` runs
the real `tea` and the Gitea Go SDK (`scripts/api-sdk`), both at pinned versions, against the built
server; the CI job `api clients` runs it.

### Search (M32)

- `GET /repos/issues/search` is the issue and pull request list across the repositories the caller may read
  (`issues::list_issues` without a repository, the service behind the global search). `team` and
  `priority_repo_id` are not applied; `owner` filters the page it reads.
- `GET /topics/search` always answers an empty list: repositories have no topics yet (E17).
- `GET /repos/search` is unchanged (`q` matches the start of the name). The qualifier search
  (`repo:`, `is:open`, ...) and the code index have no Gitea counterpart; use MCP `search` and `search_code`
  or the web search page.
## Issue extras (E09.13)

`crates/cove-api/src/routes/issue_extras.rs` adds the Gitea operations around an issue that the services
already had: reactions (issue and comment), tracked times, stopwatches, dependencies and blocks, the
pinned lists, `new_pin_allowed`, moving a pin, `issue_templates` and `issue_config`.

Deliberate differences and gaps:

- Reactions keep no time per user, so `created_at` is the epoch in lists. Adding answers `201`, or `200`
  when the caller had the reaction already.
- Times are always the caller's own: `user_name` of someone else is `403`, `created` is ignored. The
  per-issue list filters `user`, `since` and `before` on the fetched page.
- A user has one stopwatch, so `/user/stopwatches` lists at most one.
- The pin limit (3) counts issues and pull requests together, so `new_pin_allowed` reports one value for both.
- Not done: `/repos/{owner}/{repo}/times`, `/times/{user}`, `/user/times` and `/issue_config/validate`.

## Remaining surface (E09.16)

The README block counts the operations of Gitea's description that are missing. `NOT_APPLICABLE` in the
contract test lists what is left out on purpose, with the reason (ActivityPub: ADR 0010; git hook scripts:
push rules, E06.13). Nothing of Gitea's description is left unclassified: the first group is in
`routes/more.rs` (repository languages, the issue timeline, `/user/emails`, `/settings/{ui,repository,attachment}`),
the admin, organization and user half in `routes/user_surface.rs` and the repository half in
`routes/repo_more.rs`, each described below.

### Admin, organization and user operations (E09.16, `routes/user_surface.rs`)

Done in `routes/user_surface.rs` (services in `cove-core`, MCP tools in `cove-mcp/src/tools/user_surface.rs`):
`/admin/cron`, `/admin/emails` (+ `search`), `/admin/orgs`, `/admin/runners/registration-token`,
`/admin/users` (create, edit, delete, rename, badges, keys, organizations, repositories), `/gitignore/*`,
`/label/templates`, `/licenses`, `/markdown`, `/markdown/raw`, `/markup` (the renderer sits behind
`cove_core::markup::render_markup`), `/nodeinfo`, `/org/{org}/repos`, organization avatars, labels and
blocks, `/orgs/{org}/teams/search`, `/teams/{id}/activities/feeds`, `/user/avatar`, `/user/blocks`,
`/user/hooks` (the hook services take `HookTarget::User`), `/user/settings`, `/user/teams`, `/user/times`,
`/users/{username}/orgs` and `/users/{username}/subscriptions`.

Differences are listed in `DIFFERENT` of the contract test. The main ones: a block (user or organization)
removes follows both ways and refuses new follows, nothing more; badges carry a slug and an optional
description and image; `PATCH /admin/users/{username}` is several service calls, not one transaction;
`DELETE /admin/users/{username}` answers 422 for an owner of repositories (`purge` deletes the repositories);
the label templates are the sets "Default" and "Advanced".

Not applicable (`NOT_APPLICABLE`, with reasons): `/admin/unadopted*` (adoption takes an explicit path, there
is no scanned directory), `/signing-key.gpg` (the instance signs with an SSH key; the same for `/repos/{owner}/{repo}/signing-key.gpg`), `/user/gpg_key_token`
and `/user/gpg_key_verify` (a key is verified through the owner's verified e-mail addresses).

### Repository half of the remaining surface (E09.16)

All operations below `/repos/{owner}/{repo}` that were missing are classified; the handlers are in
`routes/repo_more.rs` (and `contents.rs`, `git_data.rs`, `pulls.rs` for the ones that belong there), the
exchanges in `tests/contract/repo_more.rs`.

- **Implemented:** assignees, reviewers, subscribers, issue subscriptions, the repository avatar (stored in
  `repository_avatars`, served at `/-/repo-avatar/{owner}/{name}`, shown as `avatar_url`), branch rename,
  `compare/{basehead}`, `diffpatch`, `editorconfig`, `file-contents` (GET and POST), `media` (same answer as
  `raw`: LFS pointers are resolved there), blobs, notes and annotated tags by id, `git/commits/{sha}.diff|.patch`,
  `commits/{sha}/pull`, `issue_config/validate`, comments by id (list, get, edit, delete), delete issue
  (admins), `licenses` (SPDX ids by text overlap), `merge-upstream` (fast-forward only), auto-merge
  cancellation (`DELETE pulls/{index}/merge`), review undismissal, tag protections (tag
  protection rules), repository teams (405 for a user's repository), tracked time of the repository, transfers
  (start, accept, reject) and `generate` from a template. `PATCH /repos/{owner}/{repo}` now applies `template`.
- **Not applicable:** `branch_protections/priority` (rules have no priority, the most specific pattern wins) and `/repos/{owner}/{repo}/signing-key.gpg` (the instance signs with an SSH key, there is no OpenPGP key).
- **MCP:** the `surface` toolset (`delete_issue`, `list_assignable_users`, `list_repository_time`,
  `undismiss_review`); the other operations already have tools (compare, sync fork, transfers, tag rules,
  auto merge, team repositories, templates).
- **Known limits:** `generate` ignores `git_hooks`, `webhooks`,
  `avatar`, `labels` and `protected_branch`. No gap in the ferabido library was found: notes, blobs and tag
  objects are all there.
