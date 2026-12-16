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
