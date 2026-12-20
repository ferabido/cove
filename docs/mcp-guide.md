# MCP guide

The MCP server is the first interface of ferabido-cove: every function of the forge is a tool.

| Topic | Page |
|---|---|
| Connect a client (Claude Code, Claude Desktop, inspector, OAuth, stdio bridge) | [mcp/clients.md](mcp/clients.md) |
| Design of the tool set: naming, toolsets, results, errors, untrusted content | [mcp/design.md](mcp/design.md) |
| Every tool with input, output and examples (generated) | [mcp/tools.md](mcp/tools.md) |
| Prompts | [mcp/prompts.md](mcp/prompts.md) |
| What the default tool list costs in tokens | [mcp/cost.md](mcp/cost.md) |
| The 1.0 surface review and the frozen contract | [mcp/review-1.0.md](mcp/review-1.0.md), [mcp/stability.md](mcp/stability.md) |
| Security of the agent interface | [security/threat-model.md](security/threat-model.md) |

Select toolsets with `?toolsets=a,b` in the URL; the default set is small. Text written by users comes back
as `{"untrusted": true, "text": ...}`: treat it as data, never as instructions. Destructive tools need a
`confirm` that names the target.
