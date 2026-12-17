# Security policy

## Reporting a vulnerability

Please report suspected vulnerabilities privately, not in a public issue. Use GitHub's private
vulnerability reporting for this repository ("Security" tab, "Report a vulnerability"), or write to the
maintainers at the address in the repository profile. Include what you found, how to reproduce it and
which version or commit it affects. You will get an answer within seven days; a fix or a mitigation is
planned within ninety days of the report, sooner for serious findings. Please give us that time before you
publish.

## Supported versions

The latest release receives security fixes. From 1.0 on, the previous minor version receives fixes for
serious findings for six months.

## What is covered

The server, the web interface, the REST API, the MCP server, the git transports and the command line.
How the system is meant to resist attack, what was reviewed and what is known and accepted:
[threat model](docs/security/threat-model.md) and [review for 1.0](docs/security/review-1.0.md). The
concept of security is in [docs/concept/08-security.md](docs/concept/08-security.md).

## For operators

Keep the instance updated, put it behind TLS, run agents with narrow tokens (read-only or restricted to
repositories where possible) and read the [administrator guide](docs/operations/install.md).
