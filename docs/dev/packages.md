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

## HTTP (E23.2, E23.3)

`cove_transport::packages` (merged with the git interface in `app.rs`; it shares the `interfaces.git`
switch). It translates HTTP into `cove_core::packages` and decides nothing.

- **Generic packages** (Gitea layout): `PUT|GET|DELETE /api/packages/{owner}/generic/{package}/{version}/{filename}`.
  `PUT` streams the body into the object store (201; 409 when the file exists; 413 over the quota or size
  limit), `GET` streams the file (and counts a download), `DELETE` answers 204. Credentials: Basic with a
  password or access token, or Bearer; anonymous reads work for public owners.
  `curl --user alice:TOKEN --upload-file tool.bin $BASE/api/packages/alice/generic/tool/1.0/tool.bin`
- **Container registry** (OCI distribution v2, Gitea URL layout: the image is `{owner}/{name}`):
  `GET /v2/` (challenge), `GET /v2/token`, `/v2/_catalog`, tags, manifests, blobs, upload sessions
  (monolithic with `digest`, chunked with `PATCH`, mounts with `mount` and `from`), referrers. Anonymous
  callers refused for an image get the `Bearer` challenge, as the reference registry does, so clients
  offer their credentials. Errors use the OCI JSON body.
- Not done: the OCI conformance suite and real `docker` / `podman` runs (no binaries in the test
  environment); the tests drive the same requests with an HTTP client.

## REST and webhooks (E23.4)

`cove_api::routes::packages` serves Gitea's package operations under `/api/v1/packages/{owner}`: list
(`type`, `q`), versions of a package, `-/latest`, one version (GET, DELETE), `.../files`, `-/link/{repo}` and
`-/unlink`. As in Gitea, a "package" in these answers is one version. Publishing is done by the registry
routes above. The webhook event `package` (`action` `created` or `deleted`, Gitea's `PackagePayload`) is
sent for packages linked to a repository of the hook. Checked by `crates/cove-api/tests/contract/packages.rs`
and the hooks test `a_package_event_has_giteas_package_payload_shape`.

## Package formats (E23.5 to E23.12)

Twenty client protocols are served below `/api/packages/{owner}/{format}` by one dispatcher
(`crates/cove-transport/src/formats.rs`). The protocol logic lives in `crates/cove-core/src/packages/formats/`,
one module per format on top of a shared `Registry` helper (permission checks, put, download, delete,
properties). The behaviour follows Gitea; only the paths and wire details clients check are copied, the
implementation is our own. Package blobs are stored like generic ones (shared content-addressed store, quota,
`package.created` events).

| Format | Mapping | Notes |
| --- | --- | --- |
| npm | package = name, version = semver | dist-tags are package properties `tag.<name>`; unpublish needs `-rev` |
| Cargo | package = crate | sparse index `sparse+{base}/api/packages/{owner}/cargo/`; the publish body is length-prefixed JSON plus crate; yank is in the version metadata; a bare token is accepted in `Authorization` |
| PyPI | package = normalised name | twine multipart upload, PEP 503 simple pages |
| Maven | package = `groupId:artifactId` | metadata and checksum files are generated; snapshots get version metadata |
| NuGet | package = id, version normalised | v3 service index, push (`X-NuGet-ApiKey`), flat container, registration, search; the nuspec is read from the nupkg |
| Go | package = module path | GOPROXY protocol, `!` case encoding; modules are uploaded as zip |
| Composer | package = `vendor/name` | `packages.json` with `metadata-url`; dist `shasum` is the SHA-1 Composer verifies |
| Helm | package = chart | `index.yaml` is generated; push is a multipart field `chart` |
| Debian | package = name, file per distribution and component | `PUT pool/{dist}/{comp}/upload`; `Release` and `Packages(.gz)` are generated |
| Alpine | package = pkgname | `PUT {branch}/{repo}`; `APKINDEX.tar.gz` generated per architecture, `noarch` in all |
| RPM | package = name, version = `{ver}-{rel}` | `PUT [{group}/]upload`; `repodata/repomd.xml`, primary, filelists, other generated; `/rpm.repo` and `/{group}.repo` give client files |
| Conan 2 | package = recipe name, version = `{version}` or `{version}@{user}@{channel}` | `/v1/ping`, `/v2/users/{authenticate,check_credentials}`, `/v2/conans/...` with revisions; files are kept per revision (composite key `{rrev}` or `{rrev}:{package_id}:{prev}`); `conaninfo.txt` is parsed for package search |
| Conda | package = name, version = version, file = build | `PUT [{channel}/]{file}`; `[{channel}/]{subdir}/repodata.json` (and `current_repodata.json`) generated from `info/index.json`; `.conda` and `.tar.bz2` |
| CRAN | package = R package, version = `Version` | `PUT /src` (tar.gz), `PUT /bin?platform=&rversion=` (zip, tgz); `src/contrib/PACKAGES[.gz]`, `bin/{platform}/contrib/{rversion}/PACKAGES[.gz]` list the newest version of each package |
| Chef | package = cookbook | Supermarket API under `/api/v1`: `universe`, `cookbooks`, `search`, versions, download; `POST /api/v1/cookbooks` (multipart `cookbook`, `tarball`) |
| RubyGems | package = gem name, version = gem version, file key = platform | `POST /api/v1/gems` (`gem push`), `DELETE /api/v1/gems/yank`; `specs.4.8.gz`, `latest_specs.4.8.gz`, `prerelease_specs.4.8.gz` and `quick/Marshal.4.8/*.gemspec.rz` are Ruby Marshal data written by a small writer in the module; Bundler falls back to the full index (no compact index) |
| Arch | package = pkgname, version = pkgver (with release), file key = `{repository}/{arch}` | `PUT arch/{repo}`; `{repo}/{arch}/{any name}.db` and `.files` (gzip tar, newest version per package, `any` packages in every architecture), packages next to them; `DELETE {repo}/{name}/{version}/{arch}` |
| Pub | package = pubspec name | `dart pub publish` flow (`versions/new`, `versions/newUpload`, `versions/newUploadFinish`), `api/packages/{name}[/{version}]`, `api/archives/{name}-{version}.tar.gz` |
| Swift | package = `{scope}.{name}` | SE-0292 routes: releases, release metadata, `.zip`, `Package.swift` (+ alternates via `Link`), `identifiers?url=`, `PUT` publish (multipart or bare zip), `POST login`; `Content-Version: 1` on every answer, errors as `application/problem+json` |
| Vagrant | package = box name, file = `{provider}.box` | `PUT {name}/{version}/{provider}`, `GET\|HEAD {name}` metadata document with SHA-512 checksums, `GET {name}/{version}/{provider}.box` |

Common rules:

- Credentials are Basic or Bearer; Cargo also takes a bare token and NuGet `X-NuGet-ApiKey`. A private owner
  answers 404 to outsiders, a missing login 401 with a challenge.
- Uploads are read into memory up to the quota limit (`formats::body_limit`); large artifacts therefore need
  memory of that size. Streaming uploads are an open point.
- Own minimal readers (zip, tar, ar, RPM headers, multipart, XML) are in `formats/util.rs`. `lzma-rs` (MIT)
  and `zstd` (MIT/Apache-2.0) decompress Debian control archives.

### Limits and open points

- Debian, Alpine, RPM and Arch indexes are not signed: `InRelease`, `Release.gpg` and `repository.key` answer 404.
  Clients need `[trusted=yes]`, `apk --allow-untrusted`, `gpgcheck=0` and pacman `SigLevel = Never` (`repository.key` and `*.sig` answer 404). Signing needs OpenPGP or RSA
  signatures with a server key; not done.
- RPM: only the tags the repository metadata needs are read; the file list in `primary` is limited to
  `bin/` and `/etc/` paths, as in createrepo.
- npm search is protocol-tested only; the npm client does not call it against this registry.
- Formats of #332: Conan, Conda, CRAN, Chef, Arch, RubyGems, Pub, Swift and Vagrant are done (below); with
  Debian, Alpine and RPM this completes the list of #332.
- Conan: only the v2 API (Conan 2 clients); the Conan 1 `v1` routes are not served. `GET /v2/users/authenticate`
  answers a registry token (`cvr_...`, one hour) that clients send back as Bearer. Repeated uploads of the same
  revision file are accepted (the first content is kept).
- Conda: `repodata.json.zst`/`.bz2`, pruned `current_repodata.json` and `channeldata.json` are not served
  (micromamba and conda fall back to `repodata.json`); a repodata answer reads one property per build, so
  channels with many thousands of builds are slow. `DELETE` of an archive is an addition to Gitea.
- CRAN: the binary layout of Gitea (`bin/{platform}/contrib/{rversion}`, platforms `windows` and `macosx`);
  directories of recent macOS releases (`bin/macosx/big-sur-arm64/contrib/...`) are not served. Only the
  newest version of a package is in `PACKAGES`; older ones stay downloadable. R is not installed in the test
  environment: the tests replay the requests of `install.packages()`/`available.packages()`.
- Chef: Gitea verifies the signed `X-Ops-*` headers of the Chef client against a public key of the user. This
  server does not: it takes Basic or Bearer credentials, so `knife supermarket share` cannot publish yet (the
  upload works with `curl -F cookbook='{"category":"Other"}' -F tarball=@x.tgz`). Downloads, `universe`
  (Berkshelf, Policyfile) and `knife supermarket download` need no signature. `knife` is not installed in the
  test environment; the tests replay the documented requests.
- Pub, Swift and Vagrant clients (`dart`, `swift`, `vagrant`) are not installed on the development machine: their tests replay the documented protocol over HTTP (`crates/cove-transport/tests/packages_formats/{pub_dart,swift,vagrant}.rs`) and have no real-client round trip yet. Swift: only `GET`-side manifests are served from metadata; no signing, no `PUT` metadata signatures. Vagrant: boxes are stored as uploaded, only `info.json` of a gzip box is read.
- RubyGems has no compact index (`/versions`, `/info/{gem}`) and no `/api/v1/dependencies`; Arch lists only the newest version per package in the database, as `repo-add` does.
- No MCP, web or REST changes for formats: the shared package tools list and delete format packages.

### Client round trips

`scripts/packages-clients.sh [path to ferabido-cove]` starts a server on a temporary data directory and runs real
clients against it (opt-in, never part of the normal test suite): npm, cargo, dotnet, go, conan (`CONAN=` or
`conan` in PATH; `pip install conan`), conda (micromamba, `MICROMAMBA=` or in PATH; the conda packages are made by
the script), gem/bundle (RubyGems), makepkg/pacman (Arch: the package is built with `makepkg`, pacman runs in a user
namespace with `unshare -rm` on a temporary root, database and cache, so nothing touches the system) and, from docker
images, pip/twine, Maven, Composer, Helm, apt, apk and dnf. A client that is not installed is skipped.
`CLIENTS="npm go"` selects clients, `KEEP_WORK=1` keeps the work directory, `PACKAGES_CLIENTS_NO_DOCKER=1`
skips the docker clients. The protocol tests in `crates/cove-transport/tests/packages_formats/` cover the same
requests without any client.
