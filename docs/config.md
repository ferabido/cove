# Configuration

<!-- Generated from crates/rgit-cove/src/config.rs. Do not edit; run `just docs`. -->

Nothing is required: the defaults start a server on port 3000 with the data directory `./data`.

Settings are layered; later layers win:

1. Built-in defaults.
2. A TOML file: `--config <path>` or `COVE_CONFIG`; without them `./config.toml` if it exists. A named file
that does not exist is an error.
3. Environment variables `COVE_*`.
4. Command line flags.

Unknown keys in the file and unknown `COVE_*` variables are errors, with a suggestion. Variables with the
prefixes `COVE_TEST_`, `COVE_BUILD_` and `COVE_DEV_` are ignored. `rgit-cove config show` prints every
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
| `interfaces.mcp` | `COVE_INTERFACES_MCP` | - | boolean | `true` | Serve the MCP server at `/mcp`. The local administrator session (`rgit-cove mcp --local`) stays available. |
| `interfaces.web` | `COVE_INTERFACES_WEB` | - | boolean | `true` | Serve the web UI. |
| `interfaces.api` | `COVE_INTERFACES_API` | - | boolean | `true` | Serve the REST API at `/api/v1`. |
| `mcp.allowed_origins` | `COVE_MCP_ALLOWED_ORIGINS` | - | list of origins (comma-separated in the environment) | `[]` | Browser origins allowed to call `/mcp` besides the instance's own, like `https://app.example.org` or `http://localhost:*`. Requests without an `Origin` header (every non-browser client) always pass; other origins get 403. |
| `mcp.max_request_bytes` | `COVE_MCP_MAX_REQUEST_BYTES` | - | integer (bytes) | `4194304` | Largest request body the MCP endpoint accepts (413 above it). |
| `mcp.max_sessions` | `COVE_MCP_MAX_SESSIONS` | - | integer | `64` | Most MCP sessions open at the same time; a new session beyond it is answered with 503. |
| `mcp.session_idle_secs` | `COVE_MCP_SESSION_IDLE_SECS` | - | integer (seconds) | `1800` | An MCP session without requests for this long is closed. |
| `mcp.call_timeout_secs` | `COVE_MCP_CALL_TIMEOUT_SECS` | - | integer (seconds) | `30` | Time limit of one MCP tool call. It becomes the deadline of the services and library calls the tool makes; a call over it is stopped and answered with `deadline_exceeded`. |
| `bootstrap.admin_name` | `COVE_BOOTSTRAP_ADMIN_NAME` | - | string | unset | Name of the first administrator, created at start when the instance has none (for containers). Ignored once an administrator exists. |
| `bootstrap.admin_email` | `COVE_BOOTSTRAP_ADMIN_EMAIL` | - | string | unset | E-mail address of the first administrator. |
| `bootstrap.admin_password_file` | `COVE_BOOTSTRAP_ADMIN_PASSWORD_FILE` | - | path | unset | File holding the first administrator's password (one line). Without it the administrator has no password and acts through the bootstrap token. |
| `bootstrap.token_file` | `COVE_BOOTSTRAP_TOKEN_FILE` | - | path | unset | Where the bootstrap access token (scope `all`) is written, with mode 0600. Required with `bootstrap.admin_name`. |

`--config <path>` is a flag without a setting; the file is read before the settings are merged.
