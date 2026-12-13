# Connecting MCP clients

rgit-cove speaks MCP three ways ([03-mcp.md](../concept/03-mcp.md), "Transports"):

| Way | Use it when | Who acts |
|---|---|---|
| Streamable HTTP at `<server>/mcp` | the client connects to remote servers (Claude Code, the MCP inspector) | the owner of the access token |
| stdio bridge: `rgit-cove mcp --url <server>/mcp --token-file <file>` | the client only starts local processes (Claude Desktop's configuration file) | the owner of the access token |
| local administrator: `rgit-cove mcp --local` | you administer the instance on its own machine | the instance itself (`System`), for the operating system user who owns the data directory |

The snippets below use `https://git.example.org` for the instance and `/var/lib/rgit-cove` for its data
directory; put in yours. `serve` prints the `claude mcp add` line for its own address once an
administrator exists.

## An access token

The HTTP endpoint and the bridge act as the user who owns the access token, with the token's scopes:
the scopes decide which tools exist for the connection, and a read-only token only reads.

```sh
rgit-cove admin token create florian --name claude --scopes all
```

The value is printed once. For the bridge, keep it in a file that only you can read (one token on one
line; the bridge warns when others may read the file):

```sh
umask 077
rgit-cove admin token create florian --name claude-desktop --scopes all --json | jq -r .secret > ~/.config/rgit-cove/token
```

A token never goes on a command line of the bridge (it would show in `ps` and in the shell history), and
there is no `COVE_*` variable for it: `COVE_*` variables are settings of the instance, and unknown ones are
refused.

## OAuth sign-in (no token to copy)

A client that supports the MCP authorization flow (revision 2025-11-25) needs no token: it follows the
`WWW-Authenticate` challenge of the endpoint to `/.well-known/oauth-protected-resource`, finds the instance as
authorization server (`/.well-known/oauth-authorization-server`), and sends you to `/login/oauth/authorize`.
You sign in, see which scopes (and repositories) the application asks for and where your approval is sent,
and approve. The client gets a one-hour access token and a refresh token that rotates on every use.

The client must be registered first: in **Settings > Applications** (user), for an organization or by an
administrator for the instance, or with the tools of the `applications` toolset. Register a public client
(no secret, PKCE only) for command-line and desktop tools with the redirect address the tool uses
(`http://127.0.0.1/callback` accepts any port); register a confidential client when the client can keep a
secret, and keep the secret shown once. Client id and secret go into the client's OAuth settings.
**Settings > Applications** lists the applications you authorized with a revoke button; revoking ends their
tokens at once.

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
claude mcp add --transport http rgit https://git.example.org/mcp --header "Authorization: Bearer cove_..."
```

The header, token included, is stored in Claude Code's configuration of the chosen scope (`--scope local`
by default). For a project configuration (`.mcp.json`, which is committed) keep the token in an
environment variable; Claude Code expands `${VAR}` in that file:

```json
{
  "mcpServers": {
    "rgit": {
      "type": "http",
      "url": "https://git.example.org/mcp",
      "headers": { "Authorization": "Bearer ${RGIT_COVE_TOKEN}" }
    }
  }
}
```

Through the stdio bridge, with a token file:

```sh
claude mcp add rgit -- rgit-cove mcp --url https://git.example.org/mcp --token-file /home/florian/.config/rgit-cove/token
```

As the local administrator, on the machine of the instance:

```sh
claude mcp add rgit-admin -- rgit-cove --data-dir /var/lib/rgit-cove mcp --local
```

The same as JSON:

```sh
claude mcp add-json rgit-admin '{"type":"stdio","command":"rgit-cove","args":["--data-dir","/var/lib/rgit-cove","mcp","--local"]}'
```

## Claude Desktop

Claude Desktop's configuration file starts local processes only (remote servers are added in its
settings under Connectors). It lives at `~/Library/Application Support/Claude/claude_desktop_config.json`
on macOS. Claude Desktop starts the command with a small environment, so give the binary's full path:

```json
{
  "mcpServers": {
    "rgit": {
      "command": "/usr/local/bin/rgit-cove",
      "args": [
        "mcp",
        "--url",
        "https://git.example.org/mcp",
        "--token-file",
        "/Users/florian/.config/rgit-cove/token"
      ]
    },
    "rgit-admin": {
      "command": "/usr/local/bin/rgit-cove",
      "args": ["--data-dir", "/Users/florian/rgit-cove/data", "mcp", "--local"]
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
    "rgit": {
      "type": "http",
      "url": "https://git.example.org/mcp",
      "headers": { "Authorization": "Bearer <access token>" }
    },
    "rgit-bridge": {
      "type": "stdio",
      "command": "rgit-cove",
      "args": ["mcp", "--url", "https://git.example.org/mcp", "--token-file", "/path/to/token"]
    },
    "rgit-admin": {
      "type": "stdio",
      "command": "rgit-cove",
      "args": ["--data-dir", "/var/lib/rgit-cove", "mcp", "--local"]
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
`rgit-cove admin`. It uses the data directory of the settings (`--data-dir`, `COVE_DATA_DIR`,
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

The JSON snippets and the `claude mcp add` and `rgit-cove` lines in this file are checked by
`crates/rgit-cove/tests/mcp_clients_doc.rs`: the commands and arguments they name must be accepted by
`rgit-cove`'s command line, and the URLs must name the MCP endpoint.
