# E-mail

Outgoing mail (M26: E13.3 mailer, E13.4 notification mails, E13.5 account mails). The services never send
mail themselves: they queue a **job** `mail.send`, and the worker pool of the server (`docs/dev/jobs.md`)
renders and delivers it, with retries.

| Where | What |
|---|---|
| `cove-mail` | The mailer: `Message`, `Mailer` (SMTP over `lettre`, and the log transport), `SendError` (temporary or permanent). A leaf foundation: depends on no workspace crate. |
| `cove-core` `mail` | `MailPolicy`, `Language`, `Outgoing` and `Content` (the job payload: structured, no words), `prepare` (the templates, from the catalogues in `locales/mail/`), `send_test_mail`. |
| `ferabido-cove` `mail.rs` | The wiring: `mail.*` settings to the policy and the mailer, and the handler of `mail.send`. |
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
  `ferabido-cove admin mail test <address>`. Both queue the job; the result is in `list_jobs`.

## Notification e-mails (E13.4)

`cove_core::mail::attach(&notifier, &ctx)` (called in `build_ctx` after `notifier.bind`) adds a sink to the
notification fan-out. For each recipient of a fan-out it decides in the service layer, queues one `mail.send`
job and does nothing at all while `mail.enabled` is off.

- **Who is mailed.** Only the primary address of an active account (`addresses::deliverable_address`; E13.5
  adds "verified"). Never the actor of the event itself (the fan-out has already left them out).
- **Preferences and default.** Three classes by the reason of the notification: `mentions` (mentioned or
  assigned), `participating` (follows the thread: opened, commented, subscribed) and `watching` (the
  repository is watched). Default: mentions and participating **on**, watching **off**. Reason for the
  default: owners and collaborators watch with level `all` automatically, so mailing that class would flood
  the people who did not choose it. The inbox always has every entry. Stored in `mail_preferences`
  (migration 0051, one row per changed class); tool `get_mail_preferences` / `update_mail_preferences`
  (toolset `notifications`, scopes `read:` / `write:notification`) and the page
  `/user/settings/notifications`.
- **One mail per event.** A comment that mentions a user produces a `Commented` and a `Mentioned` fan-out;
  a recipient whose text mentions them and who has `mentions` on gets only the mention mail. The job's
  unique key `notify:{user}:{issue}:{event}` makes a retried sink harmless.
- **Content.** The job payload holds facts (repository, number, title, actor, an excerpt of at most 2000
  characters, URLs, the thread id), not finished text. `prepare` renders text and HTML in the recipient's
  language and form of address (profile, else `mail.default_language` / `ui.german_address`) at send time. Events: opened, commented, mentioned,
  assigned, closed, reopened and the pull request ones (review approved, changes requested, review comment,
  merged); the pull request triggers come with the pull request milestone, the templates exist and have
  golden tests. User text is escaped in HTML and never reaches a header (subject line breaks are removed).
- **Threading.** The mail that opens a thread has `Message-ID: <cove-t{issue id}@{host of base_url}>`; every
  later mail has its own id (`<cove-t{issue}-{event}@host>`) and `In-Reply-To` / `References` pointing to the
  root, so clients thread them even if the opening mail was never mailed to that user. The subject is
  `[owner/repo] Title (#n)`, later mails `Re: ...`.
- **Unsubscribe.** `List-Unsubscribe: <{base}/unsubscribe?token=...>` and `List-Unsubscribe-Post:
  List-Unsubscribe=One-Click` (RFC 8058). The token is `{user}.{issue}.{HMAC-SHA256}` with a key kept in
  `meta` (`mail.signing_key`, created on first use); it does not expire and can only mute that user's own
  subscription of that thread. `GET /unsubscribe` asks for confirmation (link scanners fetch URLs), `POST`
  does it; the POST is exempt from the CSRF check (`cove-auth-web`, `csrf_exempt`) because the token is the
  authority and mail clients send it without a session. A forged token is `NotFound`.
- **Privacy.** A message holds the recipient's address only in `To`; no other user's address appears in any
  header or body (tested over the SMTP sink). Actors appear by user name, as on the web.

## Account e-mail (E13.5)

`cove_core::mail::accounts` (page and tool names below). Tables: `user_emails` (migration 0053: every address
of a user, the primary one too, with `verified_at` and `public`; `users.email` stays the primary address and
is kept in step) and `email_tokens` (0054: purpose `verify` or `reset`, the SHA-256 of the token, expiry, use).

- **Addresses.** At most 10 per account; an address belongs to one account, verified or not (so an
  unverified address blocks it for others until it is removed or the account is deleted). A user's own new
  address is unverified and gets a link (`VERIFY_TTL` 3 days); an administrator or `System` adds verified
  ones. A sign-up is unverified until the link is followed; users made by an administrator or the bootstrap
  are verified. Changing the primary address in the profile (`update_user`) makes the new one unverified and
  mails a link, unless an administrator changes it. Only a verified address can become primary; the primary
  one cannot be removed (`primary_email`). Only a **verified primary** address receives notifications.
  Visibility (`public`) lets others see a verified address (`list_email_addresses` for another user).
- **Links.** 32 random bytes, base64url; only the hash is stored. They work **once** and expire; `GET` of
  the link only shows a page (a scanner changes nothing), the `POST` acts. Unknown, expired and used links
  are all `NotFound` / HTTP 404. The job payload of the mail holds the token until the mail is sent (dead
  jobs show it to administrators only); the token rows are purged by the maintenance job a day after expiry
  or use (`purge_mail_tokens`).
- **Password reset.** `request_password_reset` answers `Ok` for any address (invalid, unknown, unverified,
  disabled account) and queues a mail only for a verified address of an active account; limited to 3 mails
  per address and 10 requests per client address per hour (`MailThrottle`, in memory; the address is counted
  whether or not it exists, so the limit tells nothing). The link lives one hour (`RESET_TTL`); a new request
  replaces older links. `reset_password` checks the password policy, sets it, ends **every** session
  (`sessions::rotate_in`), voids other reset links and mails a notice. Security log: `user.password_reset_requested`
  (`ok` or `blocked`), `user.password_reset`, `user.email_added/_removed/_verified/_primary_changed`.
- **Surfaces.** Pages `/forgot-password`, `/reset-password`, `/verify-email` (anonymous, rate class `auth`;
  the sign-in page links to the first when `mail.enabled`), settings page `/user/settings/emails`; MCP tools
  `list_email_addresses`, `add_email_address`, `remove_email_address`, `set_primary_email_address`,
  `set_email_address_visibility`, `resend_email_verification` (toolset `users`, scopes `read:`/`write:user`).
  Without `mail.enabled` the reset pages are 404 and links are not created.
- **Open.** An unverified address of someone else that was never confirmed cannot be taken over by anyone
  else (the owner or an administrator removes it); no login by additional address (only the primary one).

## Tests

`cove_test::smtp::SmtpSink::start(SinkOptions { starttls, implicit_tls, auth, auth_only_over_tls,
data_reply, rcpt_reply })` listens on a random loopback port, speaks TLS with a self-signed certificate for
`localhost` (test-only key in `crates/cove-test/src/`), records each message (`messages()`, `wait_for(n)`;
`Received::header`, `text()`, `html()`) and can fail on demand (`set_data_reply` makes a server fail for a
while and recover). `crates/cove-test/tests/mail_smtp.rs` tests the mailer against it (STARTTLS, implicit
TLS, an untrusted certificate, a server without STARTTLS, a right and a wrong login, 4xx and 5xx answers, an
unreachable server); `mail_jobs.rs` tests the pipeline of a running server (delivery, retry until the server
recovers, a dead job after a refused login, the password file, the log directory); `mail_notifications.rs`
tests threading, languages, the unsubscribe headers and the one-click POST end to end; `mail_accounts.rs`
tests the verification and reset flows on the web pages (used and damaged links, the limit); expiry and the
rest are in `cove-core/src/tests/mail_accounts.rs` with the manual clock.

Golden tests of the templates compare `crates/cove-core/src/mail/golden/<name>.<lang>.txt` (and
`<name>.<lang>.<form>.txt` for a language with forms: `de.formal`, `de.informal`); update them with
`COVE_DEV_UPDATE_SNAPSHOTS=1 cargo test -p cove-core --lib mail::`.

## Texts, languages and forms of address (E08.11)

The words of a mail are data, not code: `crates/cove-core/locales/mail/` holds `en.toml`, `de.toml` (the texts
that do not address the reader), `de.formal.toml` (Sie) and `de.informal.toml` (du) with the same keys. The
templates in `render.rs` and `notify_templates.rs` only pick keys (`verify.intro`, `notify.heading.mentioned`,
`footer.site`, ...) and fill `{placeholders}`; structure (heading, paragraphs, quote, button, footer) stays in
code. The files and the rules (a form is a variant of its language; the base file and the forms never share a
key; every form has the same keys) are described in `docs/dev/web.md`, section "Forms of address in German".

- **Whose form.** `style_of(ctx, user)` reads the recipient's profile when the message is queued: language
  (`language`, else `mail.default_language`) and form (`german_address`, else the instance's `ui.german_address`).
  Both go into the job payload (`Outgoing::language`, `Outgoing::form`), so the text does not change when a job
  is retried after a setting changed. A message without a form (an older job) or with one the language does
  not have is written in the default form of the language (`locale.default_form` of its base file). English
  and other languages without forms ignore the form. Messages to an address without an account (the
  administrators' test mail) use the instance default.
- **Adding a form or a language** is adding files to `locales/mail/`; `build.rs` finds them. The unit test
  `the_mail_catalogues_are_complete_and_keep_their_form` fails until every language and form has every key
  and the informal form has no `Sie`/`Ihr...` and the formal form no `du`/`dein...`; the golden tests cover
  every language and form that exists, so run them with `COVE_DEV_UPDATE_SNAPSHOTS=1` to create the new files.
  A third German form must also be added to `locales/` of `cove-web` and `cove-auth-web`, and the preference
  `german_address` accepts exactly the forms of the mail catalogue.
- **Tests.** The golden files above, `mail::tests` (the form is chosen by the recipient, then the instance,
  then the default), `tests/mail_notifications.rs` of `cove-core` (a user's choice reaches the mail) and
  `crates/cove-test/tests/mail_notifications.rs` (end to end through the SMTP sink: instance default `informal`,
  a user who chose `formal`, a user reading English).

## Incoming mail (E13.8)

Reply to a notification mail to comment, and unsubscribe by mail. `cove_core::mail::incoming`.

- **Settings.** `mail.incoming_address` (`reply@example.org`) and `mail.incoming_maildir`. Both must be set;
  otherwise nothing changes. The MTA (or a fetcher such as getmail, fetchmail, mbsync) delivers
  `reply+*@example.org` into the maildir. **IMAP polling is not implemented**: it would need a new network
  client dependency; a fetcher into a maildir gives the same result.
- **Signed reply addresses.** Notification mails carry `Reply-To: reply+r.<token>@example.org`. The token
  names user and thread and is signed with the mail signing key under the purpose `reply-thread`
  (`reply+u.<token>` with another purpose unsubscribes). Nothing is stored per mail.
- **The job `mail.poll`** runs every minute, handles up to 50 messages of `new/` and moves each to `cur/`
  (`:2,S`). A message that fails temporarily stays in `new/`.
- **What is accepted.** The token must verify; `From` must be the user's verified primary address; automatic
  mail (`Auto-Submitted`, `Precedence: bulk|list|junk`) is dropped; the first `text/plain` part is used
  (multipart, quoted-printable, base64, UTF-8 and Latin-1); quoted lines, the "wrote:" line and the signature
  are cut; at most 20,000 characters. The comment is created **as the user** through `issues::create_comment`,
  so every permission, lock and archive rule applies. A first line `unsubscribe` mutes the thread.
- **Limits.** `From` is not authenticated here (SPF/DKIM/DMARC are the MTA's job); a message delivered twice
  is commented twice.
- **Tests.** `crates/cove-test/tests/mail_incoming.rs` (sink SMTP plus a temporary maildir, no network, no
  container), parser unit tests in `incoming.rs`.
