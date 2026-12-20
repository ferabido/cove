# Actions

Gitea-style CI (epic E22). The forge plans runs from workflow files and hands jobs to **runners**:
external programs (Gitea's `act_runner`) that connect to the forge. The forge never runs a job and never
starts a process; the runner executes everything. Code: `cove_core::actions` (rules), `cove_store::actions`
(SQL, migrations 0140 to 0144), `cove_transport::runner` (HTTP), the fake runner of the tests in
`cove-test` (`FakeRunner`).

| Issue | Part | Where |
|---|---|---|
| E22.1 | Runner registration and protocol | `actions/runners.rs`, `actions/proto.rs`, `cove-transport/src/runner.rs` |
| E22.8 | Artifacts | `actions/results.rs`, `actions/artifacts.rs`, `cove-transport/src/results.rs` |
| E22.9 | Cache service | `actions/cache.rs`, `cove-transport/src/results.rs` |
| E22.7 | Secrets and variables | `actions/secrets.rs`, `cove-store/src/actions/config.rs` |

## Runner protocol (E22.1)

`act_runner` talks to `<base>/api/actions/runner.v1.RunnerService/<method>` with the Connect protocol: a
`POST` per call, `Content-Type: application/proto`, the body is the protobuf message. The five calls are
`Register`, `Declare`, `FetchTask`, `UpdateTask` and `UpdateLog`. The field numbers are those of
`actions-proto-def` of the Gitea project (MIT, `proto/runner/v1/messages.proto`); the codec in
`actions/proto.rs` is written here (varints, length-delimited fields, `Timestamp`, `Struct`; unknown
fields are skipped).

- Identity: `Register` carries a **registration token** in the message. Every other call carries the
  headers `x-runner-uuid` and `x-runner-token` (the uuid and the secret that `Register` returned).
  A wrong or missing identity is `401` with `{"code":"unauthenticated"}`, whatever was wrong.
- Errors have the Connect form (`{"code": ..., "message": ...}` with an HTTP status); the messages are
  generic. Only `application/proto` is spoken (`415` otherwise); a body may be gzip-compressed.
- The path is outside the REST quota (`/api/actions`, see `ferabido-cove/src/limits.rs`): runners poll every
  few seconds and prove themselves with a secret.
- Registration tokens are per scope (the instance, an owner, a repository); a new one replaces the old
  one. Runner secrets and registration tokens are stored as SHA-256 only and shown once.
- Labels are `name[:schema[:arg]]`; a job's `runs-on` matches the names ([`label_name`]).
- A runner is offline after 60 seconds without a call (`RUNNER_OFFLINE_AFTER`).

`ping.v1.PingService/Ping` (`/api/actions/ping.v1.PingService/Ping`, no identity) is answered too: runners
since v0.2.12 ping before they register and refuse to otherwise.

Tests use `cove_test::FakeRunner`, which speaks the protocol with the same codec. A real `act_runner` is
never started by the tests (no container, no network); the codec is checked against the field numbers of
the published `.proto` files.

## Workflow planning (E22.2)

`actions/workflow/` reads workflow files and plans them; it is pure (text and event in, jobs out).
`actions/discover.rs` reads the files of a commit and plans the workflows an event starts.

- Files: `.gitea/workflows`, or `.github/workflows` when the first directory does not exist (Gitea's
  rule); `.yml` and `.yaml`, at most 100 files of 512 KiB. A workflow with an error (YAML, no `on` or
  `jobs`, a `needs` that does not exist or loops, no `runs-on`) is left out and reported as a problem
  with its path and reason; the other workflows still run.
- YAML is read with `yaml-rust2` (already used for issue forms; no new dependency). Aliases are not
  supported. JSON is YAML, so the workflow handed to the runner is written as JSON text with the keys in
  file order: no YAML emitter.
- Triggers (`workflow/trigger.rs`): `push` (`branches`, `branches-ignore`, `tags`, `tags-ignore`, `paths`,
  `paths-ignore`) and `pull_request` (`types`, default opened, synchronize and reopened; `branches`,
  `branches-ignore` on the target branch; `paths`). Patterns are GitHub's (`*`, `**`, `?`, `+`, `[]`,
  `!`). Path filters are not applied to tag pushes; when the changed files cannot be told they let the
  event through. The other events are parsed and ignored until E22.10.
- Expressions (`workflow/expr.rs`): the language of `${{ }}` and `if:` with GitHub's coercions. The server
  knows `github`, `gitea`, `vars`, `inputs`, `matrix` and `strategy` when planning; anything else
  (`needs`, `steps`, `secrets`, `runner`, `env`, status functions, `hashFiles`) is left to the runner.
- Planning (`workflow/plan.rs`): one planned job per job and matrix combination, with `include` and
  `exclude` as GitHub defines them, at most 256 jobs. The name is `name (v1, v2)` for a matrix unless it
  has an expression. `runs-on` expressions are evaluated. A job whose `if` is decidable and false is
  planned as skipped. The payload is the whole file with that one job, its name written out and its
  matrix cut down to the combination, so the runner (which wants exactly one job) reads the values back.
  A matrix that needs the outputs of another job stays one job with the matrix as written. A `uses:` job
  (reusable workflow) is expanded, see below.
- `run-name` and the concurrency group are evaluated against the event.
- Commit messages with `[skip ci]`, `[ci skip]`, `[no ci]`, `[skip actions]` or `[actions skip]` start no
  workflow (`discover::skips_workflows`).
- The corpus of `src/tests/actions_corpus` holds workflows with the jobs they plan to (the shapes Gitea
  produces: names, `needs`, labels, skipped jobs); a new case is a `.yml` and an `.expected` file.

## Reusable workflows (E22.16)

Gitea 1.24 does not handle `jobs.<id>.uses` at all (its planner has no notion of it; a job without `runs-on`
never finds a runner). Later Gitea versions expand a local call on the server (the caller is never handed to
a runner, the called jobs are inserted). Cove does the same when planning (`Workflow::plan_with`, the files of
the commit's workflow directory are the library):

- `uses: ./.gitea/workflows/x.yml` (or `./.github/workflows/x.yml`, either finds the file of the directory
  that is read) becomes the jobs of `x.yml`, which needs `on: workflow_call`. Keys are `<caller>/<job>`, names
  `<caller name> / <job name>`; jobs with no `needs` get those of the caller, a job that needs the caller waits
  for all its jobs, the caller's `if:` applies to all (a skipped job inside the call skips what needs the call,
  where GitHub would count the call a success).
- Inputs: the declared defaults overridden by `with:` (evaluated as far as the server can, required inputs
  checked). `inputs.NAME` and `inputs['NAME']` inside `${{ }}` and `if:` of the called jobs are replaced by the
  value as an expression literal, because the runner knows no inputs of a call; `runs-on`, `if` and matrices of
  the called jobs are evaluated with them. `secrets: inherit` needs nothing (the task has the merged secrets).
- Never silent: a call that cannot be expanded (file not among the workflow files, no `workflow_call`, another
  repository `owner/repo/...@ref`, `strategy` on the caller, a cycle or more than four levels) makes the
  workflow a problem with the reason, like any broken workflow.
- Not carried: `outputs` of the call (`needs.<caller>.outputs` is empty) and `needs.<job>` inside the called
  workflow (the key is `<caller>/<job>`).

## Runs, jobs and tasks (E22.3)

Tables: `action_runs`, `action_jobs`, `action_tasks`, `action_task_steps`, `action_task_outputs`
(`cove_store::actions::runs`); services in `cove_core::actions::runs` (runs) and `::tasks` (what a runner
sees).

- A push of a branch or tag, a new pull request and every move of its head start the matching workflows:
  `RunTracker` is a task subscriber on the event bus, registered in `ferabido-cove/src/app.rs` next to the
  language tracker. It reads the workflow files of the commit, plans them (E22.2) and stores one run per
  workflow with its jobs. No new `Event` variant is published; the feed, webhooks and notifications are
  unchanged.
- States: `blocked`, `waiting`, `running`, `success`, `failure`, `cancelled`, `skipped`. A job leaves
  `blocked` when every job it needs is done: `waiting` when all succeeded or when it has an `if` (the
  runner decides), else `skipped` (`runs::resolve`, ported in behaviour from Gitea's job emitter). A run
  is the aggregate of its jobs (`runs::aggregate`).
- Assignment (`tasks::fetch_task`): the oldest waiting job whose repository is in the runner's scope
  (repository, owner, instance) and whose `runs-on` labels are all among the runner's label names. A
  disabled runner gets nothing. `known_version` is compared with the tasks version (`action_versions`
  `tasks`, bumped on every job change) so an idle poll costs one read. The job is claimed with a
  conditional update, so two runners never get one job.
- `tasks::update_task`: stores steps (`reported_steps` first), outputs and, with a result, ends the task
  and its job and settles the run. A task that was cancelled or failed on the server answers with that
  result, so the runner stops. A report on an ended task changes nothing. A runner can only report on its
  own tasks.
- Cancel, rerun, approve: `cancel_run`, `rerun` (a new task per job, attempt + 1, old tasks and logs stay),
  `approve_run`; all need write access to the code. A pull request from another repository by someone
  without write access waits for `approve_run` (`need_approval`).
- Concurrency groups: with `cancel-in-progress: true` the earlier runs of the group are cancelled; else
  the new run waits (`blocked`) until the group is free, and of several waiting runs only the newest stays.
- Timeouts: the scheduled job `actions.reap` (every minute): a running task without a report for 10
  minutes or running for 3 hours fails; a job that waits for a runner for 24 hours is cancelled.
- Ephemeral runners are deleted after their task.
- Not yet: the logs (E22.4), commit statuses (E22.5), job tokens as credentials and secrets (E22.6).

## Logs and run views (E22.4)

- Storage: one row per line in `action_task_logs` (`cove_store::actions::logs`), keyed by task and the
  index the runner counts. `tasks::update_log` stores a range idempotently: lines the server has are
  skipped, a range that starts after the next expected line is not stored and the answer (`ack_index`)
  names the line the server wants, a range after `no_more` is ignored. A line is cut at 16 KiB, a task keeps
  500 000 lines. Steps (name, state, first line, line count) come with `UpdateTask`.
- Queries (`actions::logs::get_job_log`): `Range{from, limit}`, `Tail{count}`, `Search{text, from, limit}`
  (ASCII case-insensitive `LIKE`, `%` and `_` escaped), at most 1000 lines each, together with the steps
  and whether the log is complete. A job's log is that of its current task. Read access to the code is
  enough; a private repository answers `NotFound` to strangers.
- Pages (`cove-web/src/pages/actions.rs`): `/{owner}/{repo}/actions` (filters `status`, `event`, cursor
  paging, in the URL), `/actions/runs/{n}?job=ID&q=TEXT&from=N`, the buttons (`POST .../cancel`, `/rerun`,
  `/approve`, write access) and `/actions/workflows/{file}/badge.svg?branch=`. The log is rendered by the
  server (works without JavaScript): every line escaped, ANSI SGR sequences as `ansi-*` classes
  (`ansi_html`; other escape sequences and control characters are dropped), steps as `<details>` (open
  while running or failed), lines assigned to a step by its range, else to the last started step.
- Live log: `GET .../jobs/{job}/stream?from=N` is `text/event-stream`. Event `lines` carries
  `{next, groups: [{step, html}], steps, status, label}`, event `done` ends it; the browser reconnects with
  `Last-Event-ID` (the next line). The server polls the query every 700 ms (no new subscription machinery),
  sends a comment every ~14 s and ends after 30 minutes. `assets/js/actions-log.js` appends the rendered
  HTML to the step and creates steps that appear.
- The repository header has an Actions tab for every repository (there is no Actions unit to switch yet).

## Checks (E22.5)

`actions/checks.rs` reports every change of a job's state as a commit status on the run's commit (System
actor, so `Event::CommitStatusChanged` is published like for any status). Context: `{workflow name} / {job
name} ({event})` (Gitea's form; each part cut at 100 characters), e.g. `CI / build (ubuntu) (pull_request)`;
a protection rule requires it by name or pattern (`CI / * (pull_request)`). Mapping: blocked and waiting are
`pending` (so a required check holds the merge from the moment the run exists), running is `running`,
success `success`, failure and cancelled `failure`, skipped `skipped`. The target URL is the job's page
(`/actions/runs/{n}?job=ID`). A rerun reports the same context again and replaces the state. A failing
report is logged and never undoes the job. Pull request data (`status`, `blockers`) and the merge box read
these statuses like any other; for a pull request the workflow files are read from its head commit.

## Job tokens and contexts (E22.6)

- Job token: `cvjt_` plus 40 hex characters, made when a task is handed to its runner (`tasks::fetch_task`),
  given to the job as `github.token` (and `gitea.token`), stored only as its SHA-256 in
  `action_tasks.token_hash`. `tokens::authenticate_token` (so git over HTTP, REST and MCP) hands it to
  `tasks::authenticate_job_token`, which makes a read-only `TokenActor` with the scope `read:repository`,
  restricted to the repository of the run. Its user is whoever caused the run (the repository owner when
  there is none), so it never reads more than that user may; a private repository is readable, any other
  repository is `NotFound`, nothing can be written (no push, no status, no comment). The token works only
  while the task runs: finishing, cancelling or failing the task clears the hash. It is not an access
  token row (no listing, no revoking, no audit entry of its own) and the token id on its actor is 0.
- Contexts the runner gets in the task: `context` is the `github` object (also read as `gitea`): event
  name and payload, ref, ref name and type, sha, repository, owner, actor, run id, number and attempt,
  workflow, job, `server_url`, `api_url`, base and head ref of a pull request and the token. `needs` carries
  the result and outputs of the needed jobs (matrix siblings merged). `vars` and `secrets` are the maps of
  the task (E22.7, below); `env` and `matrix`/`strategy` are the runner's own,
  read from the workflow file (the server evaluates `matrix`, `strategy`, `github`, `gitea`, `vars` and
  `inputs` when planning).

## Secrets and variables (E22.7)

`actions/secrets.rs`, tables `action_secrets` and `action_variables` (migration 0165, `cove_store::actions::config`).

- Scopes are those of runners (`RunnerScope`): the instance, an owner (user or organization) and a repository.
  The same people manage them as manage the runners of that scope.
- A secret is sealed with the instance key (AES-256-GCM, the sealing of `auth_sources::secrets` with the
  purpose `ferabido-cove actions secret v1` as associated data) and never returned: lists carry name,
  description and times. A variable is plain text and readable by those who manage the scope.
- Names are letters, digits and `_`, not starting with a digit nor with `GITHUB_` / `GITEA_` (Gitea's rule),
  case-insensitive, stored in upper case. Values 1 byte to 64 KiB, at most 1000 per kind and scope.
- Precedence: repository over owner over instance, per name. A task gets the merged maps in `secrets` and
  `vars`; `secrets` also holds `GITHUB_TOKEN` and `GITEA_TOKEN` (the job token). A run that waited for
  approval (a pull request from another repository) gets no secrets besides the token.
- `vars` is also what planning sees, so `${{ vars.X }}` in `runs-on`, `if` or a matrix is evaluated on the
  server.
- Masking: `tasks::update_log` replaces every value of a secret the job can see (and each line of a
  multi-line secret, at least 3 bytes) with `***` before it stores a line. The runner masks too; this is the
  server's second guard. The job token itself is stored only as a hash, so only the runner masks it.

## Artifacts (E22.8)

What the toolkit's `actions/upload-artifact@v4` and `download-artifact@v4` speak. Provenance: Gitea's
`artifactsv4.go` (MIT, THIRD-PARTY-NOTICES.md); the toolkit is the contract.

- **Runtime token.** The task context carries `gitea_runtime_token`, which `act_runner` passes as
  `ACTIONS_RUNTIME_TOKEN`: a JWT (HS256, key derived from the instance key) with `scp` =
  `Actions.Results:<run id>:<job id>` (the toolkit reads the ids from it), `TaskID`, `RunID`, `JobID`, valid for
  a day and only while the task runs. The job token (`cvjt_`) is accepted in its place. `act_runner` sets
  `ACTIONS_RESULTS_URL` to the instance's address, so the service is at `/twirp/github.actions.results.api.v1.ArtifactService/<Method>`
  (and again below `/api/actions_pipeline`).
- **Calls** (`results::artifact_call`, JSON bodies in protobuf-JSON form, snake_case or camelCase names):
  `CreateArtifact` makes (or, for a rerun, resets) the artifact `name` of the run and answers a signed upload
  URL; blocks are `PUT <url>&comp=block&blockid=...` (bytes land in staging files, one per block, recorded in
  `action_artifact_chunks`), `comp=blocklist` stores the order as XML (`<Latest>` entries), `FinalizeArtifact`
  joins the blocks (block list order, else arrival order), checks `size` and `sha256:` hash when sent, stores
  the file as an object and makes the artifact `available`. `ListArtifacts` (filters by name or id),
  `GetSignedArtifactURL`, `DeleteArtifact`. A call whose `workflow_run_backend_id` is not the task's run is
  `Invalid`.
- **Signed URLs** carry `sig` (HMAC over endpoint, `expires`, name and task id), `expires` (Unix seconds,
  one hour) and need no `Authorization`: the toolkit sends none to blob storage.
- **Storage.** The content is one object of the store of the attachments (`blob_sha256`); the attachment
  cleanup counts artifacts and caches as users of an object (`cove_store::attachments::blob_in_use`) and
  the upload holds the gate of the object store while it stores an object and writes its row.
- **Retention.** `actions.artifact_retention_days` (default 90, `actions::settings`); a job may ask for
  less with `expires_at`. The job `actions.cleanup` (hourly) drops expired artifacts and uploads nobody
  finished in a day. `artifact_max_mb` (default 4096) limits one artifact.
- **People.** `actions::artifacts` lists, downloads and deletes (read access to the code to read, write
  access to delete). The run page lists them with download and delete; `GET .../runs/{n}/artifacts/{id}` is the
  zip.
- **Older protocol (v1 to v3, `results_v3.rs`, `cove-transport/src/artifacts_v3.rs`).** Below
  `/api/actions_pipeline/_apis/pipelines/workflows/{run}/artifacts` (the run id of the runtime token, else
  `403`; bearer = runtime token): `POST` create (`{"Type":"actions_storage","Name","RetentionDays"}`, answers
  `fileContainerResourceUrl`, which resets an artifact of that name), `PUT <container>/upload?itemPath=<name>/<path>`
  per file with `Content-Range` (a big file comes in ranges; `Content-Encoding: gzip` is honoured), `PATCH ?artifactName=`
  confirms, `GET` lists, `GET <container>?itemPath=` lists the files and `GET <container>/download?itemPath=` serves one.
  Shared with v4: the staging chunks (block id `g|p:<start>:<path>`), limits (`artifact_max_mb` counts the decompressed
  bytes), retention, cleanup and the object store. Confirming writes one zip of stored entries (gzip files are
  decompressed) so people download the same zip as for v4; the offset and size of each file are kept in the row's
  `block_list` column for the per-file download. Differences: an artifact of one name uploaded again by a second job
  of the run replaces the first (Gitea appends); a file over 4 GiB or more than 65000 files are refused.

## Cache service (E22.9)

The toolkit's `actions/cache` talks to `ACTIONS_CACHE_URL`. `act_runner` runs its own cache server by
default; a runner with `cache.external_server` set to `https://<forge>/api/actions_pipeline` (or just the
forge's address) uses this one. Routes (`actions/cache.rs`, below `/_apis/artifactcache` and again below
`/api/actions_pipeline`): `GET cache?keys=&version=`, `POST caches`, `PATCH caches/{id}` (`Content-Range`),
`POST caches/{id}`, `GET artifacts/{id}`, `POST clean`. Calls carry the runtime token; the archive URL a hit
returns is signed (the toolkit downloads it without headers).

- Entries belong to the repository; a key and version exist once (a second `reserve` is `409`, the toolkit
  then skips the save, as with GitHub). Lookups compare lower-case keys: exact, then prefix, newest first.
- A run that waits for approval (a fork's pull request) cannot write the cache.
- Limits and retention: `cache_limit_mb` per repository (default 10 GiB; the least recently used entries go
  first, also when a reservation would not fit; one entry above the limit is refused), `cache_retention_days`
  without use (default 7), reservations not committed within an hour. The scheduled job `actions.cleanup`
  does it.

## Further triggers (E22.10)

`actions/events.rs` (the run tracker calls `on_event` for every event, `RunTracker::handle` keeps push and
pull request) and `workflow/trigger.rs`, `workflow/cron.rs`.

| Trigger | When | Runs at |
|---|---|---|
| `workflow_dispatch` | `events::dispatch_workflow` (write access to the code); the inputs are checked against the `inputs:` of the workflow (`required`, `choice` options, `boolean`, `number`, unknown names refused) and fill the `inputs` context and `github.event.inputs` | the chosen branch or tag, default branch |
| `schedule` | cron entries of the workflows on the default branch, read into `action_schedules` when the default branch moves; the job `actions.schedule` (every minute) starts the due ones | default branch head |
| `issues` | `opened`, `reopened`, `closed`, `labeled`, `unlabeled` (plain issues; pull requests have their own events) | default branch head |
| `issue_comment` | `created` (issues and pull requests) | default branch head |
| `pull_request_review` | `submitted` (`github.event.review.state`) | head of the pull request; a pull request from a fork waits for approval |
| `release` | `published` (not for drafts) | the tag |
| `create`, `delete` | a branch or tag was created (push with no old value) or deleted | the new reference; the default branch for `delete` |
| `fork` | the repository was forked, in the parent | default branch head |

`types:` filters the activities; without it every activity of the event fires. Cron: five fields, UTC,
lists, ranges, steps, month and weekday names, `@daily` and friends (`Cron::parse`); a schedule that is more
than ten minutes late when the job sees it (the instance was down) is moved on, not run, and a cron entry
the parser rejects never fires. The `label` event (label definitions created, edited, deleted) and
`workflow_run` are not triggers: Gitea 1.24 has neither (its event table in `modules/actions/github.go` lists
no such events; `workflow_run` appears only on its development branch), so a workflow listening to them is
read and never started, as there. Labels on issues are the `issues` activities `labeled` and `unlabeled`.

## Administration (E22.11)

`actions/admin.rs` (switches, workflow list, usage, `resolve_scope`), `actions/settings.rs` (limits),
`actions/cleanup.rs`, `cove-web/src/pages/actions_admin.rs`.

- **Actions as a unit.** `repositories.actions_enabled` (migration 0168, default on) is switched with
  `admin::set_repository_enabled` (those who change the repository's settings; it publishes
  `RepositoryUpdated` with `actions_enabled`). With it off `start_runs` plans nothing (push, pull request,
  schedule), `dispatch_workflow` and `rerun` answer `Conflict` `disabled`, the Actions tab is not shown and
  the pages under `/{owner}/{repo}/actions` answer 404. It is not a `Unit` of the access rules: the
  permission model is unchanged, so a repository's collaborators keep their rights.
- **Single workflows.** `action_disabled_workflows`; `set_workflow_disabled` (settings access),
  `list_workflows` (read access: file, name, events, dispatchable, disabled, problem).
- **Usage.** `repository_usage` (runs, artifacts, cache) for readers, `instance_usage` with the ten
  largest repositories for administrators.
- **Retention.** `run_retention_days` (default 365, `settings`) deletes finished runs (with their jobs,
  logs and artifact rows) that ended before the cutoff, at most 1000 per pass of `actions.cleanup`; the
  objects follow through the attachment cleanup.
- **Runners and their tokens per scope** are `actions::runners` (E22.1); `ScopeRef` names a scope as
  an interface does (instance, owner by name, repository) and `resolve_scope` turns it into a
  `RunnerScope` after the visibility check.
- **Pages.** `/{owner}/{repo}/settings/actions`: the switch, usage, workflows (switch off, start by hand
  with `name=value` inputs), secrets, variables, runners and the registration token (shown once on the
  answer to its reset). `/-/admin/actions`: limits, instance usage, instance secrets, variables and runners.
  `/user/settings/actions` and `/org/{org}/settings/actions` (`actions_owner.rs`; organization owners only) hold the
  same three parts for an owner, Gitea's paths `.../secrets`, `.../variables` and `.../runners` show the same page
  and take the forms (`POST .../secrets`, `.../secrets/delete`, `.../variables`, `.../variables/delete`,
  `.../runners/token`, `.../runners/{id}/{enable|disable|delete}`); the page is the partial
  `partials/actions_scope.html` the repository and administration pages use.

## MCP toolset `actions` (E22.12)

`cove-mcp/src/tools/actions.rs`; not on by default. Tools: `list_workflow_runs`, `get_workflow_run`
(with `failed_jobs`), `get_job_log` (steps with state and line range, `failed_steps`; `tail`, `from`/`limit`
or `search`; the text is one delimited block of `NUMBER: line`), `list_workflows`, `dispatch_workflow`,
`cancel_workflow_run`, `rerun_workflow_run`, and `list`/`set`/`delete` for `action_secrets` and
`action_variables` (scope: `repository`, `owner` or `instance`; the secret's value argument is marked
`x-secret` and never returned). The scripted scenario in `crates/cove-mcp/tests/actions_tools.rs` pushes a
workflow, lets a fake runner fail the second step and finds that step and its log lines through the tools.

## REST API (E22.13)

`cove-api/src/routes/actions.rs`; only operations of Gitea 1.24.5's description exist (the registry refuses
others). One handler per resource serves every scope: `scope_of` reads it from the matched path
(`/repos/{owner}/{repo}`, `/orgs/{org}`, `/user`, `/admin`) and `admin::resolve_scope` checks visibility.

| Resource | Routes |
|---|---|
| Runs | `GET /repos/{o}/{r}/actions/tasks` (`status`, `event`), the run's `id` is its number |
| Job log | `GET /repos/{o}/{r}/actions/jobs/{job_id}/logs`, plain text, 1000 lines, `from=` continues |
| Workflows | list, get, `disable`, `enable`, `dispatches` (`ref`, `inputs`) |
| Secrets | list (repository, organization), `PUT` (201 new, 204 replaced), `DELETE`; also `/user` |
| Variables | list, get, `POST` create (409 when it exists), `PUT` change or rename, `DELETE`; all scopes |
| Runners | list, get, delete; `registration-token` (`GET` and `POST` both make a new token: the value of an issued token is not kept) |
| Artifacts | list (`name`), of a run, get, delete, `zip` (the file itself, not a redirect) |

Deviations are named in the `DIFFERENT` list of `crates/cove-api/tests/contract.rs`. Not served because
Gitea 1.24.5's description has no such operation: a run's jobs, cancel and rerun (use MCP or the web UI).


## Compatibility suite (E22.14)

`crates/cove-core/src/tests/actions_corpus/*.yml` with `*.expected`: workflow files shaped like real
repositories (checkout, cache and artifact steps, matrices with exclude, `needs` chains and diamonds,
`if: always()`, schedule/dispatch/release/pull-request events, containers and services, defaults and
environment). The expected file is `name | needs | runs-on [| skipped]` per planned job, written by
hand from what Gitea's job planner produces (job naming `key (cell values)`, `needs` as keys, an `if` that is
false at planning time is skipped), with an optional first line `# event: <event> <ref>`. The
`end_to_end` tests in `actions_workflows.rs` run corpus files through a fake runner (no network, no
`act_runner`): order of the jobs by `needs`, `always()` after a failure, label matching of matrix cells.

## Real-runner check (E22.19, E22.20)

`scripts/dev/act-runner-smoke.sh <gitea-runner binary>` starts a throwaway ferabido-cove (debug build, port 3301,
temporary data), registers the unmodified runner with a registration token, runs it as daemon with
`container.network: host` and the job image `docker.gitea.com/runner-images:ubuntu-latest-slim`, pushes a
repository with workflows and checks the results (about 80 s). It needs docker and network and is not part
of the normal checks; it stops what it started. Tested: **`gitea-runner` v6.2.1** (the renamed `act_runner`,
https://gitea.com/gitea/runner/releases, sha256 of the `.xz` verified), docker 29.

| Scenario | Result |
|---|---|
| Registration, declare, fetch, update, log upload | needed the Ping route (fixed) |
| `actions/checkout@v4` of the forge's repository with the job token | needed two fixes (below) |
| 2-cell matrix, `needs`, secret (masked) and variable, `GITHUB_SERVER_URL`/`API_URL` | first try |
| `upload-artifact@v4` / `download-artifact@v4` (also after a rerun) | first try |
| `actions/cache@v4` with the runner's own cache server | first try |
| `actions/cache@v4` against the forge's cache service | works when `ACTIONS_CACHE_URL` is `<forge>/api/actions_pipeline/` (see below) |
| `workflow_dispatch` with inputs, failing step, `if: always()`, pull request run | first try |
| Commit statuses (push and pull request), web live log (SSE), cancel (runner stops the container), rerun | first try |
| `upload-artifact@v3` / `download-artifact@v3` (single file; directory with sub directory and a 3 MB file) | first try |
| Local reusable workflow (`uses: ./.gitea/workflows/x.yml` with `with:` inputs), started by `workflow_dispatch` | needed a fix (below) |

Found and fixed:

- **Ping.** The runner calls `ping.v1.PingService/Ping` before `Register`; the missing route made
  registration fail with "unimplemented: 404". Now `cove_transport::runner::PING_PATH`.
- **Actions URL.** The task context lacked `gitea_default_actions_url`, so the runner cloned
  `actions/checkout` from the forge itself. It is `https://github.com` now (`tasks::DEFAULT_ACTIONS_URL`).
- **Job token over git HTTP.** `actions/checkout` sends Basic `x-access-token:<cvjt_ token>`; git
  authentication only knew `cove_` tokens and treated it as a password. `git_auth` now takes `cvjt_` values
  as tokens (read-only, its repository).

- **Reusable workflow on dispatch.** `start_runs` cut the workflow files down to the dispatched one before
  planning, so the called file was "not among the workflow files". The library of files is now kept whole;
  `discover::plan_event_filtered` plans only the wanted file and skips switched-off ones (a switched-off
  workflow can still be called). The planning problem is also logged with its reason now.

Findings that need no change here:

- Since v6 the runner's `cache.external_server` is the runner's own `cache-server` product (register/revoke
  calls with a shared secret), not a forge URL: pointing it at the forge only logs 404s. With the runner's
  cache on, `ACTIONS_CACHE_URL` and `ACTIONS_RESULTS_URL` name the runner's cache server, which forwards the
  artifact calls to the forge; with `cache.enabled: false` the artifacts talk to the forge directly but
  `ACTIONS_CACHE_URL` is unset, so `actions/cache` fails unless the workflow sets it as the script's
  `cache-forge.yml` does. The forge's cache service itself works with the real toolkit (save, restore).
- The web pages need a session cookie; the log stream and pages are not served to API tokens.
