# Quick start

From nothing to an MCP client working on your own forge, in about a minute.

## 1. Start the server

Download the static binary for your system from the release page (or use the container image,
[container.md](operations/container.md)), then:

```sh
export COVE_BOOTSTRAP_ADMIN_NAME=admin
export COVE_BOOTSTRAP_ADMIN_EMAIL=admin@example.org
export COVE_BOOTSTRAP_TOKEN_FILE=$PWD/admin.token
./ferabido-cove serve
```

With no configuration the server keeps everything in `./ferabido-cove-data` (the `data_dir`), listens on
`127.0.0.1:3000` (web, MCP at `/mcp`, git over HTTP) and `127.0.0.1:2222` (git over SSH), and creates the
administrator and an access token with scope `all`. The token goes to the file (mode 0600), never to the log.
`serve` prints the exact `claude mcp add` line for its address.

## 2. Connect an MCP client

Claude Code:

```sh
claude mcp add --transport http ferabido http://127.0.0.1:3000/mcp \
  --header "Authorization: Bearer $(cat admin.token)"
```

The MCP inspector:

```sh
npx @modelcontextprotocol/inspector --cli "http://127.0.0.1:3000/mcp?toolsets=users" \
  --transport http --header "Authorization: Bearer $(cat admin.token)" --method tools/list
```

Clients with OAuth sign-in need no token; Claude Desktop uses the stdio bridge. All variants:
[mcp/clients.md](mcp/clients.md). Tools come in toolsets; the URL parameter `?toolsets=a,b` selects them,
the default set is small. Every tool: [mcp/tools.md](mcp/tools.md).

## 3. First steps

Ask the agent (for example: "create a repository hello, add a README and open an issue"). The toolset
`repositories` has `create_repository`; add it to the URL (`/mcp?toolsets=repositories,issues`). Then:

```sh
git clone http://127.0.0.1:3000/admin/hello.git
```

## 4. Make it a service

```sh
sudo ./ferabido-cove service install --with-backup-timer --print    # shows the unit and a daily backup timer
```

See [operations/install.md](operations/install.md).

## Where next

[Install](operations/install.md), [configuration](config.md), [backup and restore](operations/backup.md),
[upgrade](operations/upgrade.md), [reverse proxies and HTTPS](operations/reverse-proxy.md),
[FAQ](faq.md).
