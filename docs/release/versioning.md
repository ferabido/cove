# Versioning policy (E24.11)

From 1.0 on ferabido-cove uses semantic versioning: `MAJOR.MINOR.PATCH`.

| Change | Version |
|---|---|
| Fixes that change no documented behaviour | patch |
| New features, new settings, new tools, new API operations, new columns and tables | minor |
| Anything listed under "needs a major version" of a surface below | major |

A security fix may be a patch even when it tightens behaviour; it says so in the changelog.

## Surfaces and promises

| Surface | Promise within 1.x | Needs a major version |
|---|---|---|
| **Configuration** (file keys, `COVE_*` variables, command line flags; [config.md](../config.md)) | A key keeps its name, type and meaning. New keys are optional with a default that keeps the old behaviour. A key to be removed or renamed is deprecated for at least one minor version: it keeps working and the start log names the replacement. Unknown keys stay errors, so a typo is found. | removing or renaming a key, changing a default so that existing behaviour changes, tightening a value range |
| **MCP tools** | [mcp/stability.md](../mcp/stability.md): names, toolsets, effects, input and output properties of the frozen baseline. | as listed there |
| **REST API** (`/api/v1`) | Follows Gitea 1.24.5. Operations, parameters and fields are not removed or retyped; new operations and fields may appear. The deliberate differences from Gitea ([dev/api.md](../dev/api.md)) stay. Following a newer Gitea version adds operations in a minor version. | removing or changing an operation, a field or a status code |
| **Command line** (`ferabido-cove` commands, flags, exit codes) | Commands, flags and exit codes stay. The text of human-readable output may change; scripts rely on exit codes and on the documented machine-readable forms. | removing or renaming a command or flag, changing an exit code |
| **Git protocols and URLs** | Clone, fetch and push over HTTP and SSH, LFS, and the page URL shapes that follow Gitea keep working. | dropping a protocol or a URL shape |
| **Data directory and database** | Migrations are forward-only and are never edited after a release (checked by `scripts/upgrade-check.sh`). Any 1.x upgrades to any later 1.y without manual steps: the server copies the database first and refuses to start on a newer schema. Backups taken by 1.x restore into 1.y. | a layout that needs a manual conversion |
| **Webhook payloads** | Gitea's shapes; fields are added, not removed. | removing a field |
| **Web interface** | No promise on markup, CSS or HTML structure; texts may change. Page URLs follow the line above. | – |

Downgrading is restoring the backup that [upgrading](../operations/upgrade.md) tells you to take.

## Support

The latest minor version receives patches. The previous minor receives security fixes for six months
([SECURITY.md](../../SECURITY.md)).

## Deprecation

Deprecations are announced in the changelog, in the description of the tool or the start log of the setting,
and stay for one minor version at least. They are removed only in a major version.

## Upgrade tests

`cargo test -p cove-store upgrades` builds, for every milestone tag, a database with exactly the migrations
that tag contained (table `crates/cove-store/tests/milestone-schemas.txt`), opens it with the current
migrator and checks: the copy made first, the migrations applied, data kept, foreign keys and integrity ok.
`scripts/upgrade-check.sh` checks that no released migration changed and that the table is current; after a
new tag it is refreshed with `--update`. Limit: the databases are empty apart from one row. A migration that
transforms data is exercised by its own test; a copy of a real database of an earlier release is the
manual step 6 of the [release checklist](checklist.md).
