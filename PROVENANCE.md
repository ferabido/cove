# Provenance: what may be read and what may be ported

Rules for contributors and agents ([ADR 0007](docs/adr/0007-naming-and-provenance.md)). They keep the code of
ferabido-cove clean under the MIT license.

| Source | License | Rule |
|---|---|---|
| git (C sources) | GPL-2.0 | **Not read.** Behaviour comes from git's documentation and from experiments with the git program. Only the lead may read them, for compatibility decisions, never to copy |
| ferabido | MIT | Used as a library. Changes are made in the ferabido repository under its rules |
| Gitea, Gogs, act_runner | MIT | **May be read and ported.** Ported code or data is marked and listed (see below) |
| Forgejo from v9 on | GPL-3.0-or-later | **Not read** |
| GitLab and other copyleft forges | various | **Not read** |
| Specifications (MCP, OAuth, OCI, LFS, package formats) | - | Read and implemented |

## Porting from MIT projects

When code, data or texts are taken over from Gitea, Gogs or act_runner (not merely used as an idea):

1. Add a marker comment at the ported code, for example
   `// Ported from Gitea (MIT), modules/foo/bar.go, see THIRD-PARTY-NOTICES.md`.
2. Add an entry to [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) with origin, license, copyright and
   the place in this repository.
3. Keep the original copyright notice.

Reading a project to learn its behaviour needs neither marker nor entry; copying does.

## Not read, not copied

- Do not read git's C sources. Learn behaviour from the documentation (`git help`, the technical
  documents) and by running the git program in experiments. Tests compare results with git; they do not
  reproduce its code.
- Do not read Forgejo from v9 on or any other copyleft forge, not even to "check how they did it".
- If in doubt whether something may be read, ask the owner before reading it.

## Dependencies

Dependencies must be MIT, Apache-2.0, BSD, ISC, Zlib, MPL-2.0 (unmodified) or similarly permissive;
cargo-deny rejects GPL, AGPL and LGPL (`deny.toml`, CI job `deny`).
