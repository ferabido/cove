# Actions

Gitea-style CI (epic E22). The forge plans runs from workflow files and hands jobs to **runners**:
external programs (Gitea's `act_runner`) that connect to the forge. The forge never runs a job and never
starts a process; the runner executes everything. Code: `cove_core::actions` (rules), `cove_store::actions`
(SQL, migrations 0140 to 0144), `cove_transport::runner` (HTTP), the fake runner of the tests in
`cove-test` (`FakeRunner`).

| Issue | Part | Where |
|---|---|---|
| E22.1 | Runner registration and protocol | `actions/runners.rs`, `actions/proto.rs`, `cove-transport/src/runner.rs` |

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
- The path is outside the REST quota (`/api/actions`, see `rgit-cove/src/limits.rs`): runners poll every
  few seconds and prove themselves with a secret.
- Registration tokens are per scope (the instance, an owner, a repository); a new one replaces the old
  one. Runner secrets and registration tokens are stored as SHA-256 only and shown once.
- Labels are `name[:schema[:arg]]`; a job's `runs-on` matches the names ([`label_name`]).
- A runner is offline after 60 seconds without a call (`RUNNER_OFFLINE_AFTER`).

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
  A matrix that needs the outputs of another job stays one job with the matrix as written; `uses:` jobs
  (reusable workflows) are left out.
- `run-name` and the concurrency group are evaluated against the event.
- Commit messages with `[skip ci]`, `[ci skip]`, `[no ci]`, `[skip actions]` or `[actions skip]` start no
  workflow (`discover::skips_workflows`).
- The corpus of `src/tests/actions_corpus` holds workflows with the jobs they plan to (the shapes Gitea
  produces: names, `needs`, labels, skipped jobs); a new case is a `.yml` and an `.expected` file.
