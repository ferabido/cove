# ADR 0007: Naming and provenance

Status: accepted (owner, 2026-12-13)

## Naming

The product, its repository and its binary are called `ferabido-cove`. The owner chose the name on 2026-12-03
and confirmed it on 2026-12-13, after the project had been planned for a few hours under the working name
"ferabido-cove". That working name is not used: the ferabido workspace contains a crate `ferabido-cove` (the wire
protocol: upload-pack, receive-pack), and the two would be confused.

The crates of this workspace use the prefix `cove-`; the binary package is `ferabido-cove`. Environment
variables start with `COVE_`, access tokens with `cove_`, resource URIs use the scheme `cove://`.

The earlier plan with the same name, a drop-in replacement of Gitea, lives on as the archived repository
`ferabido-cove-dropin`.

## Provenance

| Source | License | Rule |
|---|---|---|
| git (C sources) | GPL-2.0 | Not read. Behaviour comes from git's documentation and from experiments with the git program. The lead may read them for compatibility decisions only, as in the ferabido project; agents never |
| ferabido | MIT | Used as a library; changes are made in its repository under its rules |
| Gitea, Gogs, act_runner | MIT | May be read. Ported code or data (for example the OpenAPI document, label sets, templates of messages) is marked and listed in THIRD-PARTY-NOTICES.md |
| Forgejo from v9 on | GPL-3.0-or-later | Not read |
| GitLab, other copyleft forges | various | Not read |
| Specifications (MCP, OAuth, OCI, LFS, package formats) | – | Read and implemented |

Dependencies must be MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0 (unmodified) or similar; cargo-deny rejects
GPL, AGPL and LGPL. PROVENANCE.md (M00) states these rules for contributors and agents.
