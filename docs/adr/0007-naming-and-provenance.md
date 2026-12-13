# ADR 0007: Naming and provenance

Status: proposed (2026-12-13)

## Naming

The product and its binary are called `rgit-server`. The rgit workspace already contains a crate named
`rgit-server` (the wire protocol: upload-pack, receive-pack). To avoid a clash, the crates of this
workspace use the prefix `rgs-` and the binary package is `rgs`. Whether rgit's crate is renamed is an open
question for the owner.

## Provenance

| Source | License | Rule |
|---|---|---|
| git (C sources) | GPL-2.0 | Not read. Behaviour comes from git's documentation and from experiments with the git program. The lead may read them for compatibility decisions only, as in the rgit project; agents never |
| rgit | MIT | Used as a library; changes are made in its repository under its rules |
| Gitea, Gogs, act_runner | MIT | May be read. Ported code or data (for example the OpenAPI document, label sets, templates of messages) is marked and listed in THIRD-PARTY-NOTICES.md |
| Forgejo from v9 on | GPL-3.0-or-later | Not read |
| GitLab, other copyleft forges | various | Not read |
| Specifications (MCP, OAuth, OCI, LFS, package formats) | – | Read and implemented |

Dependencies must be MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0 (unmodified) or similar; cargo-deny rejects
GPL, AGPL and LGPL. PROVENANCE.md (M00) states these rules for contributors and agents.
