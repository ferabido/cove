# E-mail

Outgoing mail (M26: E13.3 mailer, E13.4 notification mails, E13.5 account mails). The services never send
mail themselves: they queue a **job** `mail.send`, and the worker pool of the server (`docs/dev/jobs.md`)
renders and delivers it, with retries.

| Where | What |
|---|---|
| `cove-mail` | The mailer: `Message`, `Mailer` (SMTP over `lettre`, and the log transport), `SendError` (temporary or permanent). A leaf foundation: depends on no workspace crate. |
| `cove-core` `mail` | `MailPolicy`, `Language`, `Outgoing` and `Content` (the job payload: structured, no words), `prepare` (the templates, English and German), `send_test_mail`. |
| `rgit-cove` `mail.rs` | The wiring: `mail.*` settings to the policy and the mailer, and the handler of `mail.send`. |
| `cove-test` `smtp.rs` | `SmtpSink`: an in-process SMTP server that records messages (no container). |

## The mailer (E13.3)

- **Transports.** `mail.transport = smtp` (STARTTLS, TLS from the first byte, or none; `AUTH PLAIN` and
  `AUTH LOGIN`) or `log` (writes the message to the log and, with `mail.log_dir`, as an `.eml` file;
  for development). There is **no sendmail transport**: it would start a child process, which the server
  never does (`docs/concept/11-risks-and-open-questions.md`, 2026-12-15). A host that has only a local MTA is
  reached over SMTP on port 25 (`mail.security = none`).
- **TLS.** rustls with the `ring` provider and the system trust store (`rustls-native-certs`); no
  native-tls or OpenSSL. The server certificate must verify for `mail.host`; `mail.accept_invalid_certs`
  switches that off (dangerous, documented as such). With `starttls` a server that does not offer `STARTTLS`
  is refused: nothing, and no password, goes out in clear.
- **Settings.** `mail.enabled`, `transport`, `host`, `port` (0: 587, 465 or 25 by security), `security`,
  `user`, `password`, `password_file`, `from`, `helo_name`, `timeout_secs`, `accept_invalid_certs`,
  `log_dir`, `max_attempts`, `default_language` (`docs/config.md`). The password comes from the file, the
  environment (`COVE_MAIL_PASSWORD`) or the config file; `config show` prints `***`, `MailSettings`'s
  `Debug` and `cove_mail::Secret` never print it, and no error text contains it.
- **Sending is a job.** `mail.send` with an `Outgoing` payload (the address, the language, a structured
  `Content`). A job exists only if the command that caused it committed (`uow.enqueue`). Without
  `mail.enabled` nothing is queued (`mail::queue*` return `false`).
- **Failures.** `SendError::Temporary` (server unreachable, timeout, TLS or STARTTLS failure, a 4xx answer)
  becomes `JobError::retryable`: the queue's backoff (`jobs.backoff_*`) up to `mail.max_attempts`, then the
  job is dead. `SendError::Permanent` (a 5xx answer such as a refused login or recipient, an address or
  header that cannot be built, an unreadable payload, a mailer that could not be made from the settings)
  becomes `JobError::permanent`: dead at once, visible with `list_jobs` and its last error, and
  `retry_job` after the cause is fixed. A refused login is permanent on purpose: retrying a wrong
  password is useless and hammers the server.
- **Idempotence.** A job can run twice after a crash between the delivery and the deletion of the job; the
  worst case is one duplicate message. Jobs that must not be queued twice carry a `unique` key.
- **Test mail.** `mail::send_test_mail` (administrators): tool `send_test_mail` (toolset `admin`) and
  `rgit-cove admin mail test <address>`. Both queue the job; the result is in `list_jobs`.

## Tests

`cove_test::smtp::SmtpSink::start(SinkOptions { starttls, implicit_tls, auth, auth_only_over_tls,
data_reply, rcpt_reply })` listens on a random loopback port, speaks TLS with a self-signed certificate for
`localhost` (test-only key in `crates/cove-test/src/`), records each message (`messages()`, `wait_for(n)`;
`Received::header`, `text()`, `html()`) and can fail on demand (`set_data_reply` makes a server fail for a
while and recover). `crates/cove-test/tests/mail_smtp.rs` tests the mailer against it (STARTTLS, implicit
TLS, an untrusted certificate, a server without STARTTLS, a right and a wrong login, 4xx and 5xx answers, an
unreachable server); `mail_jobs.rs` tests the pipeline of a running server (delivery, retry until the server
recovers, a dead job after a refused login, the password file, the log directory).

Golden tests of the templates compare `crates/cove-core/src/mail/golden/<name>.<lang>.txt`; update them with
`COVE_DEV_UPDATE_SNAPSHOTS=1 cargo test -p cove-core --lib mail::`.
