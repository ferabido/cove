# Wiki

The wiki of a repository (E17). Code: `cove_core::wiki`, MCP toolset `wiki`, no tables (the wiki is a git
repository, nothing is stored in the database).

## Storage (E17.1)

The wiki of repository `<id>` is a second bare repository next to it, `repos/<shard>/<id>.wiki.git`
(Gitea's layout, so wikis move between the two forges as they are). `cove_git::RepoKey::wiki(id)` (the
negated id, also `cove_git::wiki_key`) is its key, so every typed operation of `RepoStorage` works on it:
the same cache, executor, deadlines and diff, log and search code serve code and wikis. It is created on
the first page written or the first push (`RepoStorage::init_if_missing`, never trashing a leftover) and
goes to the trash with the repository (`<ms>-<id>.wiki.git`). Backups take it with `repos/`. Forks do not
copy it. The branch of a wiki created by the service is `main`; a pushed wiki keeps its own (`HEAD` is
pointed at the first branch pushed, `main` or `master` first).

## Pages and names

A page is a Markdown file `<name>.md`. Gitea's rules (`wiki/names.rs`): a space in a title is a dash in
the file name; folders are real folders (up to 6 deep); the **name** is the path without `.md`, the
**title** is the last segment with spaces; segments are at most 128 characters, may not start with `.`,
`_` or `-`, end with `.` or `-`, or contain `\ : * ? " < > | # % [ ] { } ^ ~` or a backtick. `Home` is the
front page; `_Sidebar` and `_Footer` (root only) are shown on every page and are not listed. Everything
that is not `*.md` is an asset (images, PDFs), served by `read_asset` and shown by `[[image.png]]`.

Wiki links (`wiki/links.rs`, Gollum syntax) are turned into Markdown before rendering, outside code:
`[[Page]]`, `[[Text|Page]]`, `[[Page#section]]`, `[[Text|https://example.org]]`, `[[logo.png]]`,
`[[Alt|logo.png]]`. Page links are root-relative (`/Page-name`), so they work from pages in folders. The
result depends on the text only, so it can be cached by the blob id of the page.

## Services

| Function | Does |
|---|---|
| `list_pages` | the pages by name (case-insensitive), cursor paged; walks the tree at `HEAD` (at most 20,000 entries, `truncated` says when cut) |
| `get_page` | text, `sha`, last commit; `revision` (`HEAD` or a commit id) reads an older text |
| `get_layout` | sidebar, footer and whether the viewer may edit |
| `write_page` | create (`Create`), change (`Update`) or both (`Upsert`), one commit by the actor; `expected_sha` makes it a compare-and-set |
| `rename_page`, `delete_page` | one commit; rename refuses a taken name |
| `upload_asset`, `read_asset` | images and PDFs (checked against their ending), at most 8 MiB |

Reading needs the wiki unit (anonymous on public repositories), writing write access to it and, for a
token, `write:repository`; archived repositories are read-only; a unit that is off hides everything.
Conflicts: `page_exists`, `page_changed` (the page is another blob than `expected_sha`, or the branch moved
while committing). A write of the same text commits nothing (`commit` is absent). Every change publishes
`wiki.changed` (page created, updated, renamed, deleted, reverted, file added, pushed).

## Git access

`owner/repo.wiki.git` over HTTP and SSH. The suffix `.wiki` is reserved for repository names, so the
transports have no new route: `git_auth::authorize_access` sees it and decides on the wiki unit instead of
the code unit (read for fetch, write for push), with the same credentials, tokens and throttling. Fetching
a wiki that has no repository yet is `NotFound`; a push to it creates it. Pushes run through
`WikiReceiveHooks` (`wiki/git.rs`): write access is checked again, there are no branch protection rules or
repository limits, and `post_receive` fixes `HEAD` and publishes the event.

## Web pages (E17.2)

`cove-web/src/pages/wiki.rs`, templates under `templates/pages/wiki/`. All under `/{owner}/{repo}/wiki`; a
repository whose wiki unit is off has no routes (404) and no tab.

| Route | Does |
|---|---|
| `GET /wiki`, `GET /wiki/{name}` | the page (`Home` for the first), with `_Sidebar` and `_Footer` when the wiki has them; a missing page is a 404 that offers to create it to writers |
| `GET /wiki/_pages` | the pages by name, paged by cursor; writers get the picture upload form |
| `GET`/`POST /wiki/_new` | the editor for a new page (`?name=` pre-fills the name), `Create` mode |
| `GET`/`POST /wiki/_edit/{name}` | the editor; the blob read is posted back as `sha` (`expected_sha`), so a page changed meanwhile is refused with the text kept |
| `GET`/`POST /wiki/_delete/{name}` | asks first, then deletes |
| `POST /wiki/_upload` | multipart picture upload (`path`, `file`; the CSRF token is in the query, the body is not read before the check) |
| `POST /wiki/_preview` | the editor's preview: wiki links expanded, writers only |
| `GET /wiki/raw/{path}` | pictures and PDFs, through the sandboxing response of `security::user_content_response` |

The editor is the Markdown editor of M30 (`layout/editor.html`, macro `editor_with` takes the preview URL).
Rendering is `markup::render_wiki`: `wiki::expand_links`, then the renderer in document mode with the base
`/{owner}/{repo}/wiki`, so `/Page-name` links and `/images/x.png` pictures resolve against the wiki. The
render cache is keyed by repository and blob id.

## History (E17.3)

`wiki/history.rs`. A revision of a page is a commit of the wiki that changed the page's file (the log
follows renames; a deleted page keeps its revisions).

| Function | Does |
|---|---|
| `history` | the revisions of a page, newest first, paged by a cursor that carries the log position and the page name |
| `compare_revisions` | the change of the page between two commits (`from` defaults to the parent of `to`, `to` to `HEAD`) as a `DiffFile` with hunks; `WikiComparison::unified()` gives the diff text |
| `revert_page` | restores the text a page had at a commit as a new commit (`PageReverted` event, `from` is the restored commit); a deleted page is created again; the same text commits nothing; `expected_sha` guards the current page |
| `get_page` with `revision` | the old text itself |

MCP: `list_wiki_revisions`, `compare_wiki_revisions`, `revert_wiki_page`. Web: `/wiki/_history/{name}`,
`/wiki/_compare/{name}?from=&to=`, `/wiki/_revision/{commit}/{name}` (the old text, with a restore button for
writers) and `POST /wiki/_revert/{name}`.

## Search and REST (E17.4)

`wiki/search.rs`: `search_pages` looks for a plain text (not case sensitive, at most 256 bytes) in the page
files at `HEAD` through the library's grep (`*.md` only), one hit per page in path order with its first
three matching lines. The cursor carries the query and the grep position. Page names are not matched, only
the text. MCP `search_wiki`; web `/wiki/_search?q=`. The REST endpoints are described in
[api.md](api.md).
