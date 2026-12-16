# Attachments

Attachment storage (E15.1) holds the files of releases, issues, pull requests and comments. Code:
`cove_core::attachments`, `cove_store::attachments`, migration `0111_attachments.sql`.

- **Rows and objects.** A row (`attachments`) names a file (name, media type, size, public `uuid`); the
  bytes live in an object store keyed by their SHA-256 (`<data>/attachments/<2 hex>/<sha256>`). Equal
  content is stored once. The store is the `ObjectStore` trait (local directory today; the S3 variant plugs
  in behind the same trait, see the object storage issue).
- **Streaming.** Uploads are written chunk by chunk to a staging file (`<data>/attachments/tmp`) while the
  hash is computed; the limit is enforced while writing. Downloads are streams (`ByteStream`), memory stays flat.
- **Limits.** Release files: the instance `max_upload_size_mb`. Issue and comment files: 50 MiB and the
  allowed types (Gitea default list, `AttachmentPolicy`). At most 100 files per release, 20 per issue or comment.
- **Access** follows the parent: a release file is as readable as the release (drafts: writers only), an
  issue or comment file as the issue; an upload that is not attached yet is visible to its uploader only.
  Everything else is `NotFound`, so a private repository does not reveal that a file exists.
- **Cleanup.** The job `attachments.cleanup` (hourly) removes unattached rows older than 24 h, objects no row
  uses (older than one hour, checked under an exclusive gate so an upload cannot lose its object) and
  abandoned staging files.
- **Delivery.** Files are served from `/attachments/{uuid}` through the sandboxed user-content response
  (images inline, everything else as a download).

## Issues, pull requests and comments (E15.5)

- `cove_core::issues::{add_issue_attachment, begin_issue_attachment, attach_files, list_thread_attachments}`.
  Who may attach: the author of the issue or comment and whoever may write the unit (like editing it).
  At most 20 files per parent.
- **Editor flow.** The Markdown editor uploads dropped or pasted files to `POST /{owner}/{repo}/attachments`
  (multipart field `file`, CSRF in `x-csrf-token`, JSON answer `{uuid,name,url,image}`) while the text is
  written; the file is *unattached* (visible to the uploader only, removed after 24 h by the cleanup).
  The form carries the uuids in the hidden field `attachments`; the create-issue and comment handlers call
  `attach_files` after saving the text.
- `GET /attachments/{uuid}` serves a file as user content (sandboxing policy, `nosniff`; images inline,
  the rest as download). Everything the actor may not read is 404.
- MCP: toolset `attachments` (`upload_issue_attachment`, `list_issue_attachments`).
