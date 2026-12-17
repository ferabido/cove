# Packages

The package registry (E23.1 to E23.4) holds packages of users and organizations. Code: `cove_core::packages`
(services, `owners`, `blobs`, `generic`, `container`, `token`, `cleanup`), `cove_store::packages`,
migrations `0145_packages.sql`, `0146_package_settings.sql`, `0147_container_registry.sql`.

- **Model.** Package (owner, type, name) -> version -> file -> blob. Names are compared case-insensitively.
  Types: `generic` and `container` are served; the other Gitea types are known names for later milestones.
- **Blobs and deduplication.** File bytes live in the object store of the attachments (content addressed,
  `<data>/attachments/<2 hex>/<sha256>`); `package_blobs` holds sha256, sha512, sha1, md5 and size. Equal
  content is one blob and one object across files, versions and owners. Uploads hold the shared `gate`
  of the file store, the cleanup job the exclusive one, so a blob is never removed while a file is added.
- **Permissions.** Reading follows the visibility of the owner (`orgs::policy::sees`); writing needs the
  owner itself, an administrator, or for organizations a team with role write, admin or owner. Tokens need
  `read:package` or `write:package`. Deploy keys have no access. Unseen owners answer `NotFound`.
- **Quota.** Per owner, the sum of the distinct blob sizes; set by administrators (`set_quota`), 0 means none.
- **Cleanup rules.** Per owner and type: keep the newest N versions of each package, keep versions matching a
  glob, remove versions older than D days matching a glob. Deviation from Gitea: patterns are globs
  (`*`, `?`), not regular expressions. The job `packages.cleanup` runs hourly.
- **Events.** `package.created` (first file of a new version) and `package.deleted`; the feed and the
  webhook event `package` (Gitea `PackagePayload`) are produced for packages linked to a repository.
- **Container registry (E23.2).** An image is a package of type `container`; its blobs are files of the
  internal version `_upload` (named by digest), each tag is a version with the manifest and references to
  the blobs. Only sha256 digests. Tags are matched case-insensitively (deviation). Unreferenced internal
  files are removed after 24 hours.
- **Registry tokens.** `GET /v2/token` exchanges credentials (password or access token, or none for anonymous
  access) for an opaque bearer token `cvr_...`, valid for one hour, stored hashed.
- **Tools.** Toolset `packages`: list/get/delete packages and versions, link to a repository, storage,
  cleanup rules, quota. Publishing is done with the clients of the formats.
- **Pages.** `/{owner}/-/packages` and `/{owner}/-/packages/{type}/{name}/{version}`: files, install
  instructions and the repository link.

Dependencies added: `md-5` and `sha1` (RustCrypto, MIT/Apache-2.0) for the digests the Gitea API shows.
