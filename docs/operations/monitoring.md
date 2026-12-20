# Monitoring

`metrics.enabled = true` serves Prometheus text at `/metrics`. Access: a bearer token from
`metrics.token_file`; without a token file only a direct loopback peer is let in (a request with forwarded
headers is not). Names start with `cove_`: build info, uptime, requests by class, repositories, users, jobs
by state, database and repository bytes, MCP tool calls.

`/readyz` is the readiness probe (database reachable, not draining); `/healthz` is liveness.
`ferabido-cove doctor` is the on-demand deep check; the MCP tools `get_system_overview` and `run_doctor` give the
same to an agent.
