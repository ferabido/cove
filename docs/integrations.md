# Connecting CI servers and bots

ferabido-cove speaks the REST API of Gitea 1.24 (`/api/v1`, [docs/dev/api.md](dev/api.md)), sends Gitea-form
webhooks and is an OAuth2 provider, so tools that support Gitea work with it. This page says how to
connect the ones people ask for, and how far each has been tested. **Read the "Tested" lines**: only
Woodpecker has an automatic test, the others have not been run against ferabido-cove yet.

The examples use `https://git.example.org` for the instance.

## What every tool needs

- **A token or an OAuth2 application.** Bots (Renovate, Jenkins) use an access token of a user: Settings,
  Applications, or `ferabido-cove admin token create <user> --name ci --scopes <scopes>`. A server with its own
  login (Woodpecker, Drone) is registered as an OAuth2 application: Settings, Applications, "Manage OAuth2
  applications", or `POST /api/v1/user/applications/oauth2` with `confidential_client: true`. The secret is
  shown once.
- **Redirect addresses are `https`**, or `http` to a loopback address (`localhost`, `127.0.0.1`, `[::1]`).
  A CI server on a plain `http` address in a private network cannot be registered; put it behind TLS.
- **Webhook targets on internal addresses are refused.** A CI server on `127.0.0.1`, a private address or a
  `.localhost` name needs an entry in `webhooks.allowed_hosts` (`COVE_WEBHOOKS_ALLOWED_HOSTS`, comma
  separated; see [config.md](config.md)); public addresses need none. The check is the guard against
  using hooks to reach the internal network ([docs/dev/hooks.md](dev/hooks.md)).
- **Scopes.** A token needs `read:repository` to read, `write:repository` to create hooks, push and report
  statuses, `write:issue` for issues and pull requests, `read:user` and `read:organization` for the user and
  organization lookups. OAuth2 clients that ask for no scope (Woodpecker, Drone and other plain OAuth 2.0
  clients) get `read:user read:organization write:repository`; such a client must be confidential (have a
  secret), a public client has to send PKCE and a scope.

## Woodpecker

Tested: Woodpecker server and agent `v3.21.0` (the pinned version of `scripts/woodpecker-e2e.sh`), by the
CI job `woodpecker end-to-end`: sign in through ferabido-cove, repository activation, a `git push` that starts
a pipeline through the webhook, and the status reported back. The OAuth flow and every API call of
Woodpecker's Gitea driver are replayed without containers by `cargo test -p cove-api --test woodpecker`.
The job has not been run on the machine where it was written (no containers there); its first run is the
CI run of the milestone.

1. Register an OAuth2 application, confidential, with the redirect address `<WOODPECKER_HOST>/authorize`.
2. Set, on the Woodpecker server:

   ```
   WOODPECKER_GITEA=true
   WOODPECKER_GITEA_URL=https://git.example.org
   WOODPECKER_GITEA_CLIENT=<client id>
   WOODPECKER_GITEA_SECRET=<client secret>
   ```

   Use the Gitea driver.
3. Sign in to Woodpecker, activate the repository. Woodpecker creates a `gitea` hook for `push`, `create`,
   `pull_request` and `release`; it appears under Settings, Webhooks of the repository.
4. Pipelines clone with the user's token (Woodpecker uses a deploy token only against Gitea 28 and later,
   and ferabido-cove reports 1.24.5). A pipeline step that must clone needs to reach ferabido-cove by the address
   in `clone_url`.

Known limits: Woodpecker finds the changed files of a pull request with `GET .../pulls/{index}/files`
(supported). Commit statuses use the contexts `ci/woodpecker/<event>/<workflow>`.

## Jenkins

Tested: nothing. No Jenkins has been run against ferabido-cove.

Expected to work through the Gitea plugin (Gitea Organization and Gitea Server settings, "Manage Jenkins",
"System"): server URL `https://git.example.org`, a credential of the kind "Gitea Personal Access Token"
(a token with `read:repository`, `write:repository` and `read:organization`), and "Manage hooks" if
Jenkins may create the webhook itself. Without the plugin, a plain `gitea` webhook to
`https://jenkins.example.org/gitea-webhook/post` and a Pipeline job that clones with the token work as for
any Git server. The plugin reads repositories, branches and pull requests and writes statuses; the operations exist, but
the plugin's own calls have not been replayed, so there may be a gap.

## Drone

Tested: nothing. No Drone has been run against ferabido-cove.

Drone's Gitea driver is plain OAuth2 like Woodpecker's (Woodpecker is its fork). From Drone's documentation,
not from a run, the settings would be
`DRONE_GITEA_SERVER=https://git.example.org`, `DRONE_GITEA_CLIENT_ID`, `DRONE_GITEA_CLIENT_SECRET` and
`DRONE_SERVER_HOST`/`DRONE_SERVER_PROTO` for the redirect address (`<proto>://<host>/login`), registered as
a confidential OAuth2 application. Whether Drone's older Gitea client needs an endpoint that ferabido-cove
lacks has not been checked; report it (the list of missing operations is in
`README.md`, "API progress").

## Renovate

Tested: nothing. No Renovate run has been made against ferabido-cove.

Renovate has a Gitea platform that talks to `/api/v1`: `platform: "gitea"`,
`endpoint: "https://git.example.org/api/v1"`, and a token (`RENOVATE_TOKEN`) of a user that may push
branches and open pull requests: scopes `read:user`, `write:repository`, `write:issue`,
`read:organization`. Repository discovery (`autodiscover`) uses `GET /repos/search`, which ferabido-cove
implements; the filters for topics, templates and archived repositories are not applied (see
[docs/dev/api.md](dev/api.md), "Differences from Gitea"), so list the repositories explicitly if the
result matters. Renovate creates branches and pull requests, labels, comments, merges with `Do`
(`merge`, `squash`, `rebase`, `fast-forward-only`) and reads the repository's files: all of this is
implemented and covered by the contract test of the API, but no Renovate run has confirmed the combination.
Auto merge when checks succeed (`merge_when_checks_succeed`) is refused; set `automergeType` to `pr` and
let Renovate merge when the combined status is green.

## Tested tools and versions (E09.17)

`scripts/tools-check.sh` lists which clients are installed and runs every check that needs no network;
`--with-network` adds the pinned real clients (`scripts/api-smoke.sh`). "Replayed" means the test sends the
call sequence of the tool (its User-Agent, authorization and the requests it makes) from the test process, so
a tool's own bugs are not covered; "run" means the real program ran.

| Tool | Version | How | Where | Result |
|---|---|---|---|---|
| tea (Gitea CLI) | v0.9.2 | replayed; run by `api-smoke.sh` with the network | `crates/cove-api/tests/clients.rs`, `scripts/api-smoke.sh` | replay passes; the run needs `go install`, not done on 2026-12-17 |
| Gitea Go SDK | v0.20.0 | run by `api-smoke.sh` with the network | `scripts/api-sdk/main.go` | not run on 2026-12-17 (no network in this check) |
| Woodpecker | v3.21.0 | replayed (`cargo test -p cove-api --test woodpecker`), run by `scripts/woodpecker-e2e.sh` | see above | passes |
| Renovate (Gitea platform) | 39.x call order | replayed | `clients.rs`, `renovate_and_ide_plugins_find_and_read_a_repository` | passes; no real Renovate run |
| IDE plugins (JetBrains, VS Code Gitea) | first calls only | replayed | same test | passes; no real plugin run |
| Gitea JavaScript SDK, Terraform provider | none | not tested | | open |

Anything marked "not run" or "open" has no evidence beyond the contract test. Report differences as issues.

## When something does not work

Look at the deliveries of the webhook in the repository's webhook settings: each attempt keeps its
request, the answer and the reason of a failure. A `422 url: not_allowed` while creating a hook means the address needs an
entry in `webhooks.allowed_hosts`. A `401` after an OAuth sign-in usually means the client asked for a
resource or scope the application may not have; the security log names the reason.
