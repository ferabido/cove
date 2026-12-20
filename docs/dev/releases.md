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
- Not done: upload of a file by URL (needs an SSRF-guarded fetcher in `ferabido-cove`).

## Web pages (E15.6)

`crates/cove-web/src/pages/releases.rs` serves, under `/{owner}/{repo}/releases`:

| Route | What |
| --- | --- |
| `GET /releases` | releases (drafts for writers), then the tags without a release; cursor paging |
| `GET /releases/tag/{tag}` | one release with files and the source archives |
| `GET/POST /releases/new` | create or publish (`?tag=` prefills; the "generate" button fills the notes) |
| `GET/POST /releases/edit/{tag}` | edit; only a draft may change its tag |
| `GET/POST /releases/delete/{tag}` | confirmation page, optional tag deletion |
| `POST /releases/upload/{id}?_csrf=` | multipart upload of one file (works without JavaScript) |
| `POST /releases/remove/{id}/{asset}` | remove a file |
| `GET /releases/download/{tag}/{file}` | the file as sandboxed user content, counted |

The tab appears when the repository's releases unit is on; with it off the pages answer 404. Notes are
rendered by the shared Markdown renderer. All writes go through the release services, which check access.
