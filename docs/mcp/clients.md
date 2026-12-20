# Connecting MCP clients

ferabido-cove speaks MCP three ways ([03-mcp.md](../concept/03-mcp.md), "Transports"):

| Way | Use it when | Who acts |
|---|---|---|
| Streamable HTTP at `<server>/mcp` | the client connects to remote servers (Claude Code, the MCP inspector) | the owner of the access token |
| stdio bridge: `ferabido-cove mcp --url <server>/mcp --token-file <file>` | the client only starts local processes (Claude Desktop's configuration file) | the owner of the access token |
| local administrator: `ferabido-cove mcp --local` | you administer the instance on its own machine | the instance itself (`System`), for the operating system user who owns the data directory |

The snippets below use `https://git.example.org` for the instance and `/var/lib/ferabido-cove` for its data
directory; put in yours. `serve` prints the `claude mcp add` line for its own address once an
administrator exists.

## An access token

The HTTP endpoint and the bridge act as the user who owns the access token, with the token's scopes:
the scopes decide which tools exist for the connection, and a read-only token only reads.

```sh
ferabido-cove admin token create florian --name claude --scopes all
```

The value is printed once. For the bridge, keep it in a file that only you can read (one token on one
line; the bridge warns when others may read the file):

```sh
umask 077
ferabido-cove admin token create florian --name claude-desktop --scopes all --json | jq -r .secret > ~/.config/ferabido-cove/token
```

A token never goes on a command line of the bridge (it would show in `ps` and in the shell history), and
there is no `COVE_*` variable for it: `COVE_*` variables are settings of the instance, and unknown ones are
refused.

## OAuth sign-in (no token to copy)

A client that supports the MCP authorization flow (revision 2025-11-25) needs no token: it follows the
`WWW-Authenticate` challenge of the endpoint to `/.well-known/oauth-protected-resource`, finds the instance as
authorization server (`/.well-known/oauth-authorization-server`), registers itself, and sends you to
`/login/oauth/authorize`. You sign in, see which scopes (and repositories) the application asks for and where
your approval is sent, and approve. The client gets a one-hour access token, bound to the `/mcp` endpoint
(it works nowhere else), and a refresh token that rotates on every use. When a tool needs more than the
client was given, the endpoint answers `403` with the scope to ask for and the client asks you again.

A client registers itself in one of two ways, both on by default:

- **Client ID Metadata Document**: the client's id is an `https://` URL of a JSON document that names its
  redirect addresses (no secret). The server fetches it (never from a private or internal address, never
  through a redirect) and uses it for up to a day. The consent page shows the client's name with the host of
  the URL.
- **Dynamic client registration** (`POST /login/oauth/register`): the client posts its redirect addresses
  (`https`, or `http` to `127.0.0.1`, `[::1]` or `localhost`) and gets a `client_id`. Administrators switch
  it off with the instance setting `oauth_dynamic_registration`; it is rate limited, and a client nobody
  used for 30 days is deleted with its grants.

Clients that cannot do either (or confidential clients that keep a secret) are registered by hand: in
**Settings > Applications** (user), for an organization or by an administrator for the instance, or with the
tools of the `applications` toolset. Register a public client (no secret, PKCE only) with the redirect
address the tool uses (`http://127.0.0.1/callback` accepts any port); keep the secret of a confidential
client, shown once. **Settings > Applications** lists the applications you authorized, however they
registered, with a revoke button; revoking ends their tokens at once.

Which clients were tried, and how, is in [Tested clients](#tested-clients).

### Claude Code with OAuth

```sh
claude mcp add --transport http ferabido https://git.example.org/mcp
```

Without `--header`. Start Claude Code, run `/mcp`, choose the server and **Authenticate**: the browser opens
the instance's sign-in and consent page; after you approve, Claude Code stores the tokens and renews them.
It registers itself by dynamic registration (a loopback address with a free port), or with a client ID
metadata document where it offers one.

### Hosted clients that add a remote server by URL

Clients that run in the vendor's cloud (Claude on the web and in the apps, other assistants) add a remote
MCP server by its URL: **Settings > Connectors > Add custom connector**, paste `https://git.example.org/mcp`,
and leave the OAuth fields empty: the client discovers the instance as above and registers itself. The
instance must be reachable from the vendor's servers over HTTPS (a public address or a tunnel), because
the vendor, not your browser, fetches the metadata and calls the endpoint. A client that asks for client
credentials instead gets them from a hand-registered application whose redirect address is the one the
client documents.

### Tested clients

| Client | Version | How | Checked |
|---|---|---|---|
| `@modelcontextprotocol/sdk` client (what the MCP inspector and many clients are built on) | 1.32.2 (pinned in `scripts/mcp-oauth-check.sh`) | whole flow, headless: dynamic registration, authorization, tools list and call | automatic (CI job `mcp conformance`, `scripts/mcp-oauth-check.sh`) |
| Claude Code | not yet | `claude mcp add --transport http` without a header | manually checked: not yet |
| Hosted clients (Claude web and apps, others) | not yet | custom connector by URL | manually checked: not yet |

## Toolsets

The `applications` toolset (not default) has the OAuth tools: `list_oauth_grants` and `revoke_oauth_grant` for
connected applications, and `list/create/update/delete_oauth_application` and `rotate_oauth_application_secret`
for the clients of a user, an organization (owners) or the instance (administrators). A client secret is
returned once.

A session starts with the `instance` toolset only (`get_instance`, `whoami`, `list_toolsets`,
`enable_toolset`, `disable_toolset`), so the tool list costs the client little context. The model asks for
more during the session with `enable_toolset`, or the connection names them up front: append
`?toolsets=users,repositories` (or `all`) to the endpoint URL of the HTTP client or the bridge, or send the
header `X-MCP-Toolsets: users,repositories`. A local administrator session has no URL and enables its
toolsets with `enable_toolset` ([03-mcp.md](../concept/03-mcp.md#toolsets)).

## Claude Code

Over HTTP, the direct way:

```sh
claude mcp add --transport http ferabido https://git.example.org/mcp --header "Authorization: Bearer cove_..."
```

The header, token included, is stored in Claude Code's configuration of the chosen scope (`--scope local`
by default). For a project configuration (`.mcp.json`, which is committed) keep the token in an
environment variable; Claude Code expands `${VAR}` in that file:

```json
{
  "mcpServers": {
    "ferabido": {
      "type": "http",
      "url": "https://git.example.org/mcp",
      "headers": { "Authorization": "Bearer ${FERABIDO_COVE_TOKEN}" }
    }
  }
}
```

Through the stdio bridge, with a token file:

```sh
claude mcp add ferabido -- ferabido-cove mcp --url https://git.example.org/mcp --token-file /home/florian/.config/ferabido-cove/token
```

As the local administrator, on the machine of the instance:

```sh
claude mcp add ferabido-admin -- ferabido-cove --data-dir /var/lib/ferabido-cove mcp --local
```

The same as JSON:

```sh
claude mcp add-json ferabido-admin '{"type":"stdio","command":"ferabido-cove","args":["--data-dir","/var/lib/ferabido-cove","mcp","--local"]}'
```

## Claude Desktop

Claude Desktop's configuration file starts local processes only (remote servers are added in its
settings under Connectors). It lives at `~/Library/Application Support/Claude/claude_desktop_config.json`
on macOS. Claude Desktop starts the command with a small environment, so give the binary's full path:

```json
{
  "mcpServers": {
    "ferabido": {
      "command": "/usr/local/bin/ferabido-cove",
      "args": [
        "mcp",
        "--url",
        "https://git.example.org/mcp",
        "--token-file",
        "/Users/florian/.config/ferabido-cove/token"
      ]
    },
    "ferabido-admin": {
      "command": "/usr/local/bin/ferabido-cove",
      "args": ["--data-dir", "/Users/florian/ferabido-cove/data", "mcp", "--local"]
    }
  }
}
```

Restart Claude Desktop after changing the file.

## Other clients

Most clients take a server in this shape: a URL with headers for HTTP, or a command with arguments for
stdio.

```json
{
  "mcpServers": {
    "ferabido": {
      "type": "http",
      "url": "https://git.example.org/mcp",
      "headers": { "Authorization": "Bearer <access token>" }
    },
    "ferabido-bridge": {
      "type": "stdio",
      "command": "ferabido-cove",
      "args": ["mcp", "--url", "https://git.example.org/mcp", "--token-file", "/path/to/token"]
    },
    "ferabido-admin": {
      "type": "stdio",
      "command": "ferabido-cove",
      "args": ["--data-dir", "/var/lib/ferabido-cove", "mcp", "--local"]
    }
  }
}
```

The MCP inspector's command line, as the conformance check runs it:

```sh
npx @modelcontextprotocol/inspector --cli https://git.example.org/mcp --transport http --header "Authorization: Bearer cove_..." --method tools/list
```

## How the stdio modes behave

Both modes write protocol messages only to standard output; errors and logs go to standard error
(`--log-level` raises the level, `warn` by default). The exit code is 0 when the client closed standard
input (or on SIGINT or SIGTERM), 1 when the session could not be opened or the instance ended it, 2 on a
wrong command line.

**The bridge** (`--url`) relays every message unchanged between standard input and output and the HTTP
endpoint:

- A URL without a path gets `/mcp`. `http://` to another machine works but warns: the token would travel
  unencrypted. Redirects are not followed; the token goes to the URL given and nowhere else.
- Without `--token-file` the bridge connects anonymously and sees what anonymous visitors see.
- It keeps the session (`Mcp-Session-Id`, `MCP-Protocol-Version`) and opens the server's event stream for
  messages outside a request, such as `notifications/tools/list_changed`.
- When the server no longer knows the session (it restarted), the bridge opens a new one with the
  client's `initialize`, sends the message again and tells the client that the tool list changed: the
  session starts with the toolsets of the URL again; those enabled with `enable_toolset` are gone.
- A request the endpoint refuses (no connection, 401 for a wrong token, another status) is answered with a
  JSON-RPC error that says why, and the reason is written to standard error.
- When the client closes standard input, the bridge waits for the answers on their way and ends the
  session.

**The local administrator** (`--local`) needs no token: the session acts as the instance itself, like
`ferabido-cove admin`. It uses the data directory of the settings (`--data-dir`, `COVE_DATA_DIR`,
`config.toml`):

- On a running instance it asks the server for an MCP session on the control socket
  `<data>/control.sock` and relays standard input and output to it. The server's shutdown ends the session
  (exit code 1).
- On a stopped instance the command opens the data directory and serves the session itself. It holds the
  instance lock as long as the session lasts, so the server cannot start meanwhile; prefer a running
  server for long sessions.
- Whoever can open the data directory or reach the socket (the operating system user the server runs as)
  owns the instance anyway: its database, keys and repositories. The session gives nothing beyond that
  ([08-security.md](../concept/08-security.md), "Local administration").
- `interfaces.mcp = false` switches off the HTTP endpoint only; the local administrator session stays.

The JSON snippets and the `claude mcp add` and `ferabido-cove` lines in this file are checked by
`crates/ferabido-cove/tests/mcp_clients_doc.rs`: the commands and arguments they name must be accepted by
`ferabido-cove`'s command line, and the URLs must name the MCP endpoint.
