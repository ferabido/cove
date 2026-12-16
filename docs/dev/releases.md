# Releases

Releases (E15.2) and generated release notes (E15.4). Code: `cove_core::releases`, `cove_store::releases`,
migration `0110_releases.sql`, MCP toolset `releases`.

- A release names a **tag** (unique per repository), has a title, Markdown notes, `draft` and `prerelease`
  flags, an author and files ([attachments](attachments.md) with the release as parent).
- **Latest** is computed on every read: the newest published release that is no pre-release.
- **Drafts** are visible to people who may write the releases unit only, make no tag and publish no event.
  Publishing creates the tag (lightweight, at `target`, default branch when empty) through
  `code_write::create_tag`, so branch protection and the push event apply. A draft may change its tag name.
- **Events**: `release.published`, `release.updated` (also for changes of the files of a published
  release), `release.deleted` (also when a published release becomes a draft). The feed hides them when
  the releases unit is off.
- **Delete** keeps the tag unless `delete_tag` is set.
- **Tags without a release**: `list_unreleased_tags`.
- **Release notes**: `generate_release_notes` drafts Markdown from the first-parent history
  `previous..target`; commits that are the merge commit of a merged pull request are listed as that
  pull request. At most 200 entries. The previous tag is the newest tag older than the target unless given.
- Not done: upload of a file by URL (needs an SSRF-guarded fetcher in `rgit-cove`).
