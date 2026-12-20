# User guide

For people who use an ferabido-cove instance, in the web interface, with git, or through an agent. Every
function exists as an MCP tool, so what is described here can also be asked of an agent
([mcp-guide.md](mcp-guide.md)).

## Getting started

Sign in (or register, if the instance allows it) at the address of the instance. Add an SSH public key
under Settings > SSH keys, or create an access token under Settings > Applications, to use git. Turn on
two-factor authentication or a passkey under Settings > Security. The language, the theme and the form of
address (German) are in Settings > Appearance; the web interface follows the browser language otherwise.
The keyboard command palette opens with `Ctrl+K`.

## Repositories and code

Create a repository (private by default) or import one by URL; fork, star and watch others. Browse
files, history, blame, branches, tags and compare views in the browser; edit and upload files there, which
makes a commit without a clone. Clone over HTTP or SSH with the addresses on the repository page. Code
search, the file finder and the global search are in the header. Large files go through Git LFS.
Details: [dev/code.md](dev/code.md), [dev/code-write.md](dev/code-write.md), [dev/lfs.md](dev/lfs.md),
[dev/forks.md](dev/forks.md), [dev/archives.md](dev/archives.md).

## Working together

- **Issues** with labels, milestones, assignees, mentions, references and closing keywords, templates and
  forms, reactions, pins, locks, due dates, dependencies and time tracking
  ([dev/closing-keywords.md](dev/closing-keywords.md)).
- **Pull requests**: diff, inline review, approvals, suggestions, conflict resolution, auto-merge,
  CODEOWNERS, all merge styles ([dev/pulls.md](dev/pulls.md), [dev/protection.md](dev/protection.md)).
- **Projects** boards ([dev/projects.md](dev/projects.md)), **wiki** ([dev/wiki.md](dev/wiki.md)),
  **releases** with files ([dev/releases.md](dev/releases.md)), **packages** ([dev/packages.md](dev/packages.md)),
  **Actions** workflows ([dev/actions.md](dev/actions.md)).
- **Notifications** and watching ([dev/notifications.md](dev/notifications.md)), activity feeds and
  insights ([dev/activity.md](dev/activity.md)).

## Organizations and access

Organizations own repositories; teams give members roles. Repository roles, collaborators, deploy keys and
branch protection are on the repository's settings pages ([dev/protection.md](dev/protection.md)).
Signed commits are verified against your GPG and SSH keys ([dev/signing.md](dev/signing.md)).

## Connecting tools

Webhooks and commit statuses ([dev/hooks.md](dev/hooks.md)), mirrors ([dev/mirrors.md](dev/mirrors.md)),
CI servers and bots ([integrations.md](integrations.md)), the REST API ([api.md](api.md)), and sign-in
with another account (OpenID Connect, OAuth2) set up by the administrator.

## Accessibility and languages

The interface targets WCAG 2.2 AA ([dev/accessibility.md](dev/accessibility.md)), works from 360 px
([dev/responsive.md](dev/responsive.md)) and is available in English and German
([dev/translations.md](dev/translations.md) for adding a language).
