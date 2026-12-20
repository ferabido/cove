# Configuration

<!-- Generated from crates/ferabido-cove/src/config.rs. Do not edit; run `just docs`. -->

Nothing is required: the defaults start a server on port 3000 with the data directory `./data`.

Settings are layered; later layers win:

1. Built-in defaults.
2. A TOML file: `--config <path>` or `COVE_CONFIG`; without them `./config.toml` if it exists. A named file
that does not exist is an error.
3. Environment variables `COVE_*`.
4. Command line flags.

Unknown keys in the file and unknown `COVE_*` variables are errors, with a suggestion. Variables with the
prefixes `COVE_TEST_`, `COVE_BUILD_` and `COVE_DEV_` are ignored. `ferabido-cove config show` prints every
effective value and its source.

| TOML key | Environment variable | Flag | Type | Default | Description |
|---|---|---|---|---|---|
| `base_url` | `COVE_BASE_URL` | `--base-url` | string (URL) | unset | Public URL of the instance, used in links and clone URLs. Derived from the listen address when not set. |
| `data_dir` | `COVE_DATA_DIR` | `--data-dir` | path | `"./data"` | Directory that holds everything the instance owns (database, repositories, keys, caches). |
| `log.format` | `COVE_LOG_FORMAT` | `--log-format` | `text` or `json` | `"text"` | Log output format: human-readable lines or one JSON object per line. |
| `log.level` | `COVE_LOG_LEVEL` | `--log-level` | string (tracing filter) | `"info"` | Log filter in the syntax of `tracing_subscriber::EnvFilter`, for example `info` or `info,cove_store=debug`. |
| `http.listen` | `COVE_HTTP_LISTEN` | `--listen` | socket address | `"0.0.0.0:3000"` | Address and port the HTTP server listens on. |
| `http.request_timeout_secs` | `COVE_HTTP_REQUEST_TIMEOUT_SECS` | - | integer (seconds) | `60` | Longest time a request may take before it is answered with 503. Streaming git transfers set their own limits. |
| `http.shutdown_grace_secs` | `COVE_HTTP_SHUTDOWN_GRACE_SECS` | - | integer (seconds) | `30` | Longest time a shutdown waits for requests in flight before it closes them. |
| `http.trusted_proxies` | `COVE_HTTP_TRUSTED_PROXIES` | - | list of addresses or CIDR ranges (comma-separated in the environment) | `[]` | Reverse proxies whose `Forwarded` and `X-Forwarded-For` headers are believed, like `10.0.0.0/8` or `fd00::/8`. A request from any other peer is attributed to its socket address. Empty: no proxy is trusted. |
| `http.tls_cert_file` | `COVE_HTTP_TLS_CERT_FILE` | - | path | unset | Built-in HTTPS: the certificate chain in PEM form, leaf first. Needs `http.tls_key_file`. Without both the server speaks plain HTTP (behind a reverse proxy that ends TLS, or on a trusted network). HTTP/2 is offered through ALPN. |
| `http.tls_key_file` | `COVE_HTTP_TLS_KEY_FILE` | - | path | unset | Built-in HTTPS: the private key in PEM form (PKCS#8, PKCS#1 or SEC1). Needs `http.tls_cert_file`. |
| `http.tls_reload_secs` | `COVE_HTTP_TLS_RELOAD_SECS` | - | integer (seconds) | `300` | How often the certificate files are looked at; a changed pair (a renewed certificate) is used for new connections without a restart. A pair that does not load is logged and the old one stays in use. |
| `http.redirect_listen` | `COVE_HTTP_REDIRECT_LISTEN` | - | socket address | unset | With built-in HTTPS: a second address (for example `0.0.0.0:80`) that answers every plain-HTTP request with a redirect to HTTPS. |
| `interfaces.mcp` | `COVE_INTERFACES_MCP` | - | boolean | `true` | Serve the MCP server at `/mcp`. The local administrator session (`ferabido-cove mcp --local`) stays available. |
| `interfaces.web` | `COVE_INTERFACES_WEB` | - | boolean | `true` | Serve the web UI. |
| `interfaces.api` | `COVE_INTERFACES_API` | - | boolean | `true` | Serve the REST API at `/api/v1`. |
| `interfaces.git` | `COVE_INTERFACES_GIT` | - | boolean | `true` | Serve git over HTTP: clone and fetch at `/{owner}/{repo}.git`. |
| `auth.block_internal_addresses` | `COVE_AUTH_BLOCK_INTERNAL_ADDRESSES` | - | boolean | `false` | Refuse requests of the authentication sources (OpenID Connect discovery, token exchange, userinfo, avatars) to loopback, private, link-local and other non-public addresses. Off by default, because identity providers are often inside the network; switch it on when only public providers are used. |
| `webhooks.allowed_hosts` | `COVE_WEBHOOKS_ALLOWED_HOSTS` | - | list of host names or addresses (comma-separated in the environment) | `[]` | Hosts a webhook may call although they are, or resolve to, a loopback, private, link-local or other non-public address. Without an entry here such targets are refused, so a hook cannot be used to reach the internal network. An entry is a host name (`ci.internal`), `*.suffix` for every name below a domain, or an IP address. Public targets need no entry. |
| `webhooks.timeout_secs` | `COVE_WEBHOOKS_TIMEOUT_SECS` | - | integer (seconds) | `10` | How long one webhook request may take, connecting and reading the answer included (1 to 120). |
| `webhooks.max_attempts` | `COVE_WEBHOOKS_MAX_ATTEMPTS` | - | integer | `5` | How often one webhook delivery is tried, the first attempt included, before it is marked failed (1 to 20). The wait between attempts follows `jobs.backoff_*`. |
| `mirrors.min_interval_secs` | `COVE_MIRRORS_MIN_INTERVAL_SECS` | - | integer (seconds) | `600` | The shortest interval a pull mirror or a push mirror may have (at least 1). Mirrors reach hosts under the same rules as webhooks: `webhooks.allowed_hosts` lists the non-public hosts they may use. |
| `mirrors.default_interval_secs` | `COVE_MIRRORS_DEFAULT_INTERVAL_SECS` | - | integer (seconds) | `28800` | The interval of a pull mirror that is made without one (8 hours). |
| `mirrors.timeout_secs` | `COVE_MIRRORS_TIMEOUT_SECS` | - | integer (seconds) | `3600` | How long an import by URL or one synchronisation of a mirror may take (10 to 86400). A transfer that is not finished by then is cancelled. |
| `lfs.enabled` | `COVE_LFS_ENABLED` | - | boolean | `true` | Serve Git LFS: the batch API and the basic transfer at `/{owner}/{repo}.git/info/lfs`, the locks API and `git-lfs-authenticate` over SSH. Off: every LFS request is answered with 501. |
| `lfs.max_object_mb` | `COVE_LFS_MAX_OBJECT_MB` | - | integer (megabytes) | `0` | The largest LFS object accepted (0: no limit). A larger object is refused per object in the batch response (413). |
| `lfs.repository_quota_mb` | `COVE_LFS_REPOSITORY_QUOTA_MB` | - | integer (megabytes) | `0` | The most LFS data one repository may hold (0: no limit). An object that does not fit is refused (413). |
| `lfs.token_ttl_secs` | `COVE_LFS_TOKEN_TTL_SECS` | - | integer (seconds) | `900` | How long the bearer tokens in the actions of a batch response and from `git-lfs-authenticate` stay valid (30 to 86400). |
| `lfs.archive_include` | `COVE_LFS_ARCHIVE_INCLUDE` | - | boolean | `false` | Put the content of Git LFS files the repository holds into `.tar` and `.tar.gz` archives instead of their pointer files (as Gitea's option does). `.zip` archives always contain the pointers. Off by default: an archive then stays small and is the same for every viewer. |
| `storage.backend` | `COVE_STORAGE_BACKEND` | - | `local` or `s3` | `"local"` | Where attachments, package files, LFS objects and the artifacts and caches of Actions are stored: `local` (a directory of the data directory, the default) or `s3` (an S3-compatible bucket). Move the data between them with `ferabido-cove storage migrate`. |
| `storage.s3_endpoint` | `COVE_STORAGE_S3_ENDPOINT` | - | string (URL) | `""` | The endpoint of the S3 server, for example `https://s3.eu-central-1.amazonaws.com` or `http://minio:9000`. |
| `storage.s3_region` | `COVE_STORAGE_S3_REGION` | - | string | `"us-east-1"` | The region the requests are signed for (`us-east-1` for most S3-compatible servers). |
| `storage.s3_bucket` | `COVE_STORAGE_S3_BUCKET` | - | string | `""` | The bucket. It must exist. |
| `storage.s3_prefix` | `COVE_STORAGE_S3_PREFIX` | - | string | `""` | A prefix for every object key, empty or ending in `/`, so several instances can share a bucket. |
| `storage.s3_access_key` | `COVE_STORAGE_S3_ACCESS_KEY` | - | string | `""` | The access key id. |
| `storage.s3_secret_key` | `COVE_STORAGE_S3_SECRET_KEY` | - | string (secret) | unset | The secret access key. Prefer the environment variable or `storage.s3_secret_key_file` over the config file. It is never logged, and `config show` prints `***`. |
| `storage.s3_secret_key_file` | `COVE_STORAGE_S3_SECRET_KEY_FILE` | - | path | unset | A file holding the secret access key (one line); wins over `storage.s3_secret_key`. |
| `storage.s3_path_style` | `COVE_STORAGE_S3_PATH_STYLE` | - | boolean | `true` | Address the bucket as `endpoint/bucket/key` (true, the default, what MinIO and most other servers want) or as `bucket.endpoint/key` (false, virtual-hosted style, for AWS). |
| `storage.s3_presign_downloads` | `COVE_STORAGE_S3_PRESIGN_DOWNLOADS` | - | boolean | `false` | Answer LFS downloads (without a Range header) with a redirect to a pre-signed bucket URL that is valid for `lfs.token_ttl_secs`, instead of streaming the bytes through this server. The bucket must be reachable by the clients. |
| `mail.enabled` | `COVE_MAIL_ENABLED` | - | boolean | `false` | Send e-mail: notification mails, address verification and password reset. Off: nothing is queued and the pages for password reset and address verification are not offered. |
| `mail.transport` | `COVE_MAIL_TRANSPORT` | - | `smtp` or `log` | `"smtp"` | `smtp` delivers to an SMTP server (`mail.host`). `log` writes every message to the log (and to `mail.log_dir`) for development. There is no sendmail transport: the server starts no child process. |
| `mail.host` | `COVE_MAIL_HOST` | - | string (host name) | `""` | The SMTP server. The certificate of the server must be valid for this name. |
| `mail.port` | `COVE_MAIL_PORT` | - | integer | `0` | The SMTP port. 0: 587 for `starttls`, 465 for `tls`, 25 for `none`. |
| `mail.security` | `COVE_MAIL_SECURITY` | - | `starttls`, `tls` or `none` | `"starttls"` | `starttls` upgrades the connection and refuses a server that does not offer it; `tls` encrypts from the first byte; `none` sends in clear (a trusted local relay only). |
| `mail.user` | `COVE_MAIL_USER` | - | string | unset | The user name for `AUTH PLAIN` / `AUTH LOGIN`. Unset: no login. |
| `mail.password` | `COVE_MAIL_PASSWORD` | - | string (secret) | unset | The password of `mail.user`. Prefer the environment variable or `mail.password_file` over the config file. It is never logged, and `config show` prints `***`. |
| `mail.password_file` | `COVE_MAIL_PASSWORD_FILE` | - | path | unset | A file holding the password of `mail.user` (one line); wins over `mail.password`. |
| `mail.from` | `COVE_MAIL_FROM` | - | string (address) | `"ferabido-cove <noreply@localhost>"` | The sender of every message: `noreply@example.org` or `Forge <noreply@example.org>`. |
| `mail.helo_name` | `COVE_MAIL_HELO_NAME` | - | string (host name) | `""` | The name sent in `EHLO`. Empty: this machine's host name. |
| `mail.timeout_secs` | `COVE_MAIL_TIMEOUT_SECS` | - | integer (seconds) | `30` | How long to wait for connecting and for each answer of the SMTP server before the attempt fails (and is retried later). |
| `mail.accept_invalid_certs` | `COVE_MAIL_ACCEPT_INVALID_CERTS` | - | boolean | `false` | Accept a server certificate that does not verify (self-signed, wrong name). Dangerous: it removes the protection TLS gives against a man in the middle. |
| `mail.log_dir` | `COVE_MAIL_LOG_DIR` | - | path | unset | With `mail.transport = log`: also write every message as an `.eml` file into this directory. |
| `mail.incoming_maildir` | `COVE_MAIL_INCOMING_MAILDIR` | - | path | unset | A maildir (with `new/` and `cur/`) that incoming mail is delivered into by your MTA or a fetcher (getmail, fetchmail, mbsync). The job `mail.poll` reads it every minute: a reply to a notification mail becomes a comment, a reply starting with `unsubscribe` mutes the thread. Needs `mail.incoming_address`. Empty: replies by mail are off. |
| `mail.incoming_address` | `COVE_MAIL_INCOMING_ADDRESS` | - | address | `""` | The mailbox the maildir belongs to, for example `reply@example.org`. Notification mails get the `Reply-To` `reply+r.<signed token>@example.org`, so the MTA must deliver `reply+*@example.org` into `mail.incoming_maildir`. Empty: replies by mail are off. |
| `mail.max_attempts` | `COVE_MAIL_MAX_ATTEMPTS` | - | integer | `8` | How often delivery of one message is tried (with `jobs.backoff_*` between the attempts) before the job is dead; administrators see dead jobs with `list_jobs`. |
| `mail.default_language` | `COVE_MAIL_DEFAULT_LANGUAGE` | - | `en` or `de` | `"en"` | The language of mails to users who have chosen none. |
| `ui.german_address` | `COVE_UI_GERMAN_ADDRESS` | - | `formal` or `informal` | `"formal"` | The form of address in German texts (pages, messages, e-mails) for everybody who chose none: `formal` (Sie) or `informal` (du). Each user can choose their own in the appearance settings. Other languages are not affected. |
| `git.max_concurrent_packs` | `COVE_GIT_MAX_CONCURRENT_PACKS` | - | integer | `0` | Most fetches that generate a pack at the same time. Further fetches wait up to a minute for a free slot, then get 503 with `Retry-After`. 0: the number of processors. |
| `git.max_push_bytes` | `COVE_GIT_MAX_PUSH_BYTES` | - | integer | `2147483648` | The most one push may send, in bytes. A larger push is refused with a message to the client (`receive.maxInputSize`); read when a repository is opened, so a change applies after a restart. 0: no limit. |
| `ssh.enabled` | `COVE_SSH_ENABLED` | - | boolean | `true` | Serve the built-in SSH server (public key authentication only; git over SSH). Host keys are generated in `<data_dir>/ssh` on the first start. |
| `ssh.listen` | `COVE_SSH_LISTEN` | - | socket address | `"0.0.0.0:2222"` | Address and port the SSH server listens on. |
| `ssh.advertised_host` | `COVE_SSH_ADVERTISED_HOST` | - | host name | `""` | The host name shown in SSH clone URLs. Empty (the default): the host of the instance's URL. Only for display; the server listens where `ssh.listen` says. |
| `ssh.advertised_port` | `COVE_SSH_ADVERTISED_PORT` | - | integer (port) | `0` | The port shown in SSH clone URLs. 0 (the default): the port of `ssh.listen`. On 22 the URLs are the short `git@host:owner/repo.git`; set it when a port forwarding or `CAP_NET_BIND_SERVICE` makes SSH reachable on 22 (see `docs/dev/git.md`). |
| `ssh.rsa_host_key` | `COVE_SSH_RSA_HOST_KEY` | - | boolean | `false` | Also generate and offer an RSA host key, for old clients without Ed25519. Ed25519 is always offered. |
| `ssh.max_connections` | `COVE_SSH_MAX_CONNECTIONS` | - | integer | `100` | Most SSH connections open at the same time; further ones are closed at once. |
| `ssh.max_connections_per_address` | `COVE_SSH_MAX_CONNECTIONS_PER_ADDRESS` | - | integer | `10` | Most SSH connections open at the same time from one client address (IPv6: one /64 network). |
| `ssh.auth_timeout_secs` | `COVE_SSH_AUTH_TIMEOUT_SECS` | - | integer (seconds) | `30` | Time a client has from connecting to a finished authentication before the connection is closed. |
| `ssh.idle_timeout_secs` | `COVE_SSH_IDLE_TIMEOUT_SECS` | - | integer (seconds) | `600` | Time after which an SSH connection without traffic is closed. |
| `ssh.max_auth_attempts` | `COVE_SSH_MAX_AUTH_ATTEMPTS` | - | integer | `6` | Authentication attempts one SSH connection may make before it is closed. |
| `mcp.allowed_origins` | `COVE_MCP_ALLOWED_ORIGINS` | - | list of origins (comma-separated in the environment) | `[]` | Browser origins allowed to call `/mcp` besides the instance's own, like `https://app.example.org` or `http://localhost:*`. Requests without an `Origin` header (every non-browser client) always pass; other origins get 403. |
| `mcp.max_request_bytes` | `COVE_MCP_MAX_REQUEST_BYTES` | - | integer (bytes) | `4194304` | Largest request body the MCP endpoint accepts (413 above it). |
| `mcp.max_sessions` | `COVE_MCP_MAX_SESSIONS` | - | integer | `64` | Most MCP sessions open at the same time; a new session beyond it is answered with 503. |
| `mcp.session_idle_secs` | `COVE_MCP_SESSION_IDLE_SECS` | - | integer (seconds) | `1800` | An MCP session without requests for this long is closed. |
| `mcp.call_timeout_secs` | `COVE_MCP_CALL_TIMEOUT_SECS` | - | integer (seconds) | `30` | Time limit of one MCP tool call. It becomes the deadline of the services and library calls the tool makes; a call over it is stopped and answered with `deadline_exceeded`. |
| `maintenance.interval_secs` | `COVE_MAINTENANCE_INTERVAL_SECS` | - | integer (seconds) | `3600` | Seconds between runs of the periodic purges: ended sessions, accounts whose deletion grace period is over, tool calls and security log entries past `audit_retention_days`, unused dynamically registered OAuth clients, the repository trash. The first run is one interval after the start. 0 switches the purges off. |
| `maintenance.repository_interval_secs` | `COVE_MAINTENANCE_REPOSITORY_INTERVAL_SECS` | - | integer (seconds) | `604800` | Seconds between runs of repository maintenance over all repositories: garbage collection, the commit-graph and the measurement of the sizes, one repository after the other, never blocking pushes. The first run is one interval after the start (default one week). 0 switches it off. `ferabido-cove maintain` and the MCP tool `run_repository_maintenance` run it by hand. |
| `last_commits.cache_bytes` | `COVE_LAST_COMMITS_CACHE_BYTES` | - | integer (bytes) | `268435456` | The most the cache of last commits per directory entry may hold (an estimate of the stored rows' size). Above it the least recently used maps are deleted. 0 switches the cache and its jobs off: every directory listing then walks the history within `last_commits.quick_budget_ms`. |
| `last_commits.quick_budget_ms` | `COVE_LAST_COMMITS_QUICK_BUDGET_MS` | - | integer (milliseconds) | `150` | How long a request may walk the history to find the last commit of every entry of a directory. When that is not enough the request answers with the entries found so far and a job finishes the rest. |
| `last_commits.job_budget_secs` | `COVE_LAST_COMMITS_JOB_BUDGET_SECS` | - | integer (seconds) | `120` | How long the job that completes a partial directory answer may walk the history. A walk that is not finished by then fails the job (visible to administrators with `list_jobs`). |
| `jobs.workers` | `COVE_JOBS_WORKERS` | - | integer | `4` | Background jobs (mail, webhooks and other deferred work) that run at the same time. 0 starts no workers: jobs queue up and nothing runs them. |
| `jobs.shutdown_grace_secs` | `COVE_JOBS_SHUTDOWN_GRACE_SECS` | - | integer (seconds) | `30` | At shutdown the workers stop taking jobs and the server waits this long for running jobs. Jobs still running then are interrupted and run again at the next start. |
| `jobs.poll_interval_ms` | `COVE_JOBS_POLL_INTERVAL_MS` | - | integer (milliseconds) | `1000` | How often an idle worker, and the scheduler of periodic tasks, looks for due work. A cheap read; a new job waits this long at most. |
| `jobs.lease_secs` | `COVE_JOBS_LEASE_SECS` | - | integer (seconds) | `300` | How long a worker holds a job before another worker may take it over (a crashed or hung worker). Running jobs renew the lease every third of it. |
| `jobs.backoff_base_secs` | `COVE_JOBS_BACKOFF_BASE_SECS` | - | integer (seconds) | `10` | The wait before the second attempt of a failed job; it doubles with every further failure, with a random spread of 20 percent. |
| `jobs.backoff_max_secs` | `COVE_JOBS_BACKOFF_MAX_SECS` | - | integer (seconds) | `3600` | The longest wait between two attempts of a failed job. |
| `jobs.dead_retention_days` | `COVE_JOBS_DEAD_RETENTION_DAYS` | - | integer (days) | `30` | Dead jobs (failed for good) are kept this long for inspection with `list_jobs`, then deleted. 0 keeps them until an administrator deletes them. |
| `rate_limit.enabled` | `COVE_RATE_LIMIT_ENABLED` | - | boolean | `true` | Rate limiting of the HTTP endpoints. Turn it off only when a proxy in front does it. |
| `rate_limit.max_keys` | `COVE_RATE_LIMIT_MAX_KEYS` | - | integer | `10000` | The most addresses or tokens each limiter remembers; beyond it the stalest are forgotten, so memory stays bounded. |
| `rate_limit.auth_per_minute` | `COVE_RATE_LIMIT_AUTH_PER_MINUTE` | - | integer (requests per minute) | `60` | Average requests per minute one client address (IPv6: one /64 network) may make to sign-in, sign-up, setup and consent pages. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers. |
| `rate_limit.auth_burst` | `COVE_RATE_LIMIT_AUTH_BURST` | - | integer (requests) | `20` | Requests one client address may make at once to sign-in, sign-up, setup and consent pages before the per-minute rate applies. |
| `rate_limit.oauth_per_minute` | `COVE_RATE_LIMIT_OAUTH_PER_MINUTE` | - | integer (requests per minute) | `120` | Average requests per minute one client address (IPv6: one /64 network) may make to OAuth token, revocation, registration and user info endpoints. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers. |
| `rate_limit.oauth_burst` | `COVE_RATE_LIMIT_OAUTH_BURST` | - | integer (requests) | `40` | Requests one client address may make at once to OAuth token, revocation, registration and user info endpoints before the per-minute rate applies. |
| `rate_limit.mcp_per_minute` | `COVE_RATE_LIMIT_MCP_PER_MINUTE` | - | integer (requests per minute) | `1200` | Average requests per minute one client address (IPv6: one /64 network) may make to the MCP endpoint. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers. |
| `rate_limit.mcp_burst` | `COVE_RATE_LIMIT_MCP_BURST` | - | integer (requests) | `300` | Requests one client address may make at once to the MCP endpoint before the per-minute rate applies. |
| `rate_limit.api_per_minute` | `COVE_RATE_LIMIT_API_PER_MINUTE` | - | integer (requests per minute) | `1200` | Average requests per minute one client address (IPv6: one /64 network) may make to the REST API under `/api/`. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers. |
| `rate_limit.api_burst` | `COVE_RATE_LIMIT_API_BURST` | - | integer (requests) | `300` | Requests one client address may make at once to the REST API under `/api/` before the per-minute rate applies. |
| `rate_limit.git_per_minute` | `COVE_RATE_LIMIT_GIT_PER_MINUTE` | - | integer (requests per minute) | `1200` | Average requests per minute one client address (IPv6: one /64 network) may make to git over HTTP. Over it the answer is 429 with `Retry-After` and `RateLimit-*` headers. |
| `rate_limit.git_burst` | `COVE_RATE_LIMIT_GIT_BURST` | - | integer (requests) | `300` | Requests one client address may make at once to git over HTTP before the per-minute rate applies. |
| `rate_limit.token_per_minute` | `COVE_RATE_LIMIT_TOKEN_PER_MINUTE` | - | integer (requests per minute) | `1200` | Average requests per minute one access token may make to MCP, the API or git, whatever address they come from. |
| `rate_limit.token_burst` | `COVE_RATE_LIMIT_TOKEN_BURST` | - | integer (requests) | `300` | Requests one access token may make at once. |
| `rate_limit.sign_in_account_free_attempts` | `COVE_RATE_LIMIT_SIGN_IN_ACCOUNT_FREE_ATTEMPTS` | - | integer | `5` | Failed sign-ins of one account (whether or not it exists) that cost nothing; each further failure blocks the account for twice as long as the one before. |
| `rate_limit.sign_in_address_free_attempts` | `COVE_RATE_LIMIT_SIGN_IN_ADDRESS_FREE_ATTEMPTS` | - | integer | `20` | The same per client address (IPv6: per /64 network). |
| `rate_limit.sign_in_base_delay_secs` | `COVE_RATE_LIMIT_SIGN_IN_BASE_DELAY_SECS` | - | integer (seconds) | `2` | The block after the first failure beyond the free ones. It doubles with every further failure. |
| `rate_limit.sign_in_max_delay_secs` | `COVE_RATE_LIMIT_SIGN_IN_MAX_DELAY_SECS` | - | integer (seconds) | `900` | The longest sign-in block. |
| `security.hsts_max_age_secs` | `COVE_SECURITY_HSTS_MAX_AGE_SECS` | - | integer (seconds) | `31536000` | `max-age` of the `Strict-Transport-Security` header. It is sent only when `base_url` is `https://`. 0 turns it off. |
| `security.hsts_include_subdomains` | `COVE_SECURITY_HSTS_INCLUDE_SUBDOMAINS` | - | boolean | `false` | Add `includeSubDomains` to the HSTS header. |
| `security.hsts_preload` | `COVE_SECURITY_HSTS_PRELOAD` | - | boolean | `false` | Add `preload` to the HSTS header. Set it only when the domain is on the browsers' preload list. |
| `security.user_content_host` | `COVE_SECURITY_USER_CONTENT_HOST` | - | string (host name) | unset | A separate host name for user content (raw files, attachments), like `usercontent.example.org`; point it at the same server. Requests with this `Host` reach only the user content routes and carry no session cookie. Unset: user content is served from the main host with `Content-Security-Policy: sandbox`. |
| `auth.reverse_proxy.enabled` | `COVE_AUTH_REVERSE_PROXY_ENABLED` | - | boolean | `false` | Sign in the web interface the user a trusted reverse proxy names in a header (needs `auth.reverse_proxy.trusted_proxies`). The proxy must remove that header from client requests. Git over HTTP, SSH and MCP are not affected. |
| `auth.reverse_proxy.user_header` | `COVE_AUTH_REVERSE_PROXY_USER_HEADER` | - | string (header name) | `"X-Forwarded-User"` | The header with the user name of a request from a trusted proxy. |
| `auth.reverse_proxy.email_header` | `COVE_AUTH_REVERSE_PROXY_EMAIL_HEADER` | - | string (header name) | `""` | The header with the e-mail address, used when an account is created. Empty: none is read; a made-up address on `reverse-proxy.invalid` is used. |
| `auth.reverse_proxy.full_name_header` | `COVE_AUTH_REVERSE_PROXY_FULL_NAME_HEADER` | - | string (header name) | `""` | The header with the full name, used when an account is created. Empty: none is read. |
| `auth.reverse_proxy.trusted_proxies` | `COVE_AUTH_REVERSE_PROXY_TRUSTED_PROXIES` | - | list of addresses or CIDR ranges (comma-separated in the environment) | `[]` | The proxies whose user header is believed, like `127.0.0.1`, `10.0.0.0/8` or `fd00::/8`; compared with the socket address of the connection, never with a forwarded one. Required when the method is enabled. |
| `auth.reverse_proxy.auto_create` | `COVE_AUTH_REVERSE_PROXY_AUTO_CREATE` | - | boolean | `false` | Create an account for a user the proxy names who has none. The registration policy and the e-mail domain allow-list apply: `closed` creates nothing, `open` an active account, `approval` a disabled one that waits for an administrator. |
| `bootstrap.admin_name` | `COVE_BOOTSTRAP_ADMIN_NAME` | - | string | unset | Name of the first administrator, created at start when the instance has none (for containers). Ignored once an administrator exists. |
| `bootstrap.admin_email` | `COVE_BOOTSTRAP_ADMIN_EMAIL` | - | string | unset | E-mail address of the first administrator. |
| `bootstrap.admin_password_file` | `COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE` | - | path | unset | File holding the first administrator's password (one line). Without it the administrator has no password and acts through the bootstrap token. |
| `bootstrap.token_file` | `COVE_BOOTSTRAP_TOKEN_FILE` | - | path | unset | Where the bootstrap access token (scope `all`) is written, with mode 0600. Required with `bootstrap.admin_name`. |
| `database.url` | `COVE_DATABASE_URL` | - | string | unset | PostgreSQL builds only (cargo feature `pg-store`): the connection URL `postgres://user:password@host/database`. SQLite builds refuse a value. Prefer `database.url_file`. |
| `database.url_file` | `COVE_DATABASE_URL_FILE` | - | path | unset | PostgreSQL builds only: a file holding the connection URL (one line). |
| `database.schema` | `COVE_DATABASE_SCHEMA` | - | string | unset | PostgreSQL builds only: the schema of the instance inside the database (created when missing). Default: the connection's default schema. |
| `metrics.enabled` | `COVE_METRICS_ENABLED` | - | boolean | `false` | Serve Prometheus metrics at `/metrics`: requests, git calls, database queries, background jobs, tool calls, sizes. Off by default. |
| `metrics.token_file` | `COVE_METRICS_TOKEN_FILE` | - | path | unset | A file holding the bearer token (one line) a scraper sends as `Authorization: Bearer <token>`. Without it `/metrics` answers requests from the machine itself (loopback) only. |

`--config <path>` is a flag without a setting; the file is read before the settings are merged.
