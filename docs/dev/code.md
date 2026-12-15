# Reading code (E07.1, E07.2)

Read-only queries on a repository at a revision: resolve a name to a commit, list branches and tags, list
a directory, find files, read file content. Two layers:

- `cove_git::code` (`crates/cove-git/src/code/`): typed operations on `RepoStorage`, built on the
  executor (bounded blocking pool, `Deadline`, `Cancel`). Types of `cove-git` only; no rgit type leaks.
  Every operation that takes a revision resolves it **inside the same library call**, so one call sees one
  state of the repository.
- `cove_core::code` (`crates/cove-core/src/code/`): services `fn(&Ctx, &Actor, input) -> Result<_, Error>`.
  They check read access to the code unit through the repository access rules (a private repository is
  `NotFound` to those without access), validate input, apply limits and map git errors to `Invalid`
  fields. Output types are `Serialize`; lists are `Page<T>` with keyset cursors.

New operations (history, blame, diff, search, ...) are typed functions of `cove_git::code` plus a service in
`cove_core::code`; reuse `rev::resolve`, `locate` and `split_path`, `authorize`, `revision_of`, `path_of`,
`git_error` and `page_of`.

## Revisions

A revision is a plain name, never an expression: `HEAD`, a branch, a tag (slashes allowed), a full
`refs/...` name, or an object id of 4 hex digits or more (peeled to a commit; annotated tags are peeled).
Order: `HEAD`, `refs/...`, a full id, branches, tags, an abbreviated id. `main~3`, `@{1}`, `:/text` are not
evaluated (they can walk the whole history). Unknown: `Invalid revision/unknown`; ambiguous short id:
`Invalid revision/ambiguous`; a repository without commits has no `HEAD`.

Paths are `/`-separated from the root; leading and trailing `/` are ignored, `""` is the root; empty, `.`
and `..` components are `Invalid path/invalid`. Symbolic links are never followed (a path through a link is
unknown). Names that are not UTF-8 are shown lossy.

## `cove_git::code` (signatures)

All are `async fn` on `RepoStorage`, take the repository id (`impl Into<RepoKey>`), a `deadline`, and return
`Result<_, GitError>`. New `GitError` variants: `RevisionNotFound`, `AmbiguousRevision`, `PathNotFound`,
`InvalidPath`, `NotADirectory`, `NotAFile`.

```rust
resolve_revision(id, spec: &str, deadline) -> Revision
list_references(id, ListReferences, deadline) -> ReferenceList           // branches or tags, keyset by name
list_directory(id, ListDirectory, deadline) -> DirectoryListing          // dirs first, then rest; keyset
last_commits(id, LastCommitsRequest, deadline) -> LastCommitsResult      // one walk, time budget
find_files(id, FindFiles, deadline) -> FoundFiles                        // fuzzy path, walk limit
path_info(id, rev: &str, path: &str, deadline) -> PathInfo               // kind, size, link target, LFS
read_file(id, ReadFile, deadline) -> FileBytes                           // byte range, at most 64 MiB
stream_file(id, StreamFile, deadline) -> FileStream                      // Stream<Item = io::Result<Bytes>>
// free functions
split_path(&str) -> Result<Vec<&str>, GitError>
fuzzy_score(query: &[char], path: &str) -> Option<i32>
parse_lfs_pointer(&[u8]) -> Option<LfsPointer>
```

- `Revision { spec, kind: RevisionKind, ref_name, commit: ObjectId, tree: ObjectId }`.
- `ListReferences { kind: RefKind, after, contains, limit, divergence, base }`; items carry the peeled
  commit, tag object, commit time, summary, author and, on request, `Divergence { ahead, behind }` against
  the base (one shared `ahead_behind_many` walk per page). Tags that lead to a tree or blob are left out.
- `ListDirectory { rev, path, after: Option<EntryPosition>, limit }`; `EntryPosition { directory, name }`
  is the keyset cursor. Sizes are read for the entries of the page only. `EntryKind`: `File`,
  `Executable`, `Directory`, `Symlink`, `Submodule` (the entry id is the other repository's commit).
- `last_commits` is separate on purpose: it is the expensive part and the place for a cache.
- `FindFiles { rev, query, under, limit, max_visited }`: subsequence match, ignoring case; scores favour
  consecutive characters, word and path-component starts and matches in the file name. `truncated` says the
  walk stopped at `max_visited`.
- `PathInfo { revision, path, kind, id, size, symlink_target, lfs }` also answers directories.
- `FileStream`: chunks of at most 64 KiB through a channel of 4 chunks, so memory stays flat for any
  blob (tested with 1 GiB: the resident set grows by well under 64 MiB). A slow consumer does not hold a
  library thread past the deadline (the producer polls its `Cancel` token while waiting); dropping the
  stream cancels the read; an error during the transfer is the last item (`TimedOut` for the deadline).
  `offset` is skipped by reading (blobs have no random access).

Test support (`GitRepo::test_commit`, `TestEdit`, `test_annotated_tag`, `test_write_blob_from`) builds
history through the library; compiled for unit tests and the `test-support` feature only.

## `cove_core::code` (signatures)

```rust
resolve_revision(ctx, actor, repo: RepoRef, rev: Option<&str>) -> ResolvedRevision
list_branches(ctx, actor, ListBranches { repo, query, divergence, page }) -> Page<Branch>
list_tags(ctx, actor, ListTags { repo, query, divergence, page }) -> Page<Tag>
list_directory(ctx, actor, ListDirectory { repo, rev, path, last_commits, page }) -> Directory
find_files(ctx, actor, FindFiles { repo, rev, query, under, limit }) -> FoundFiles
stat_path(ctx, actor, repo, rev: Option<&str>, path: &str) -> PathStat
read_file(ctx, actor, ReadFile { repo, rev, path, lines, max_bytes }) -> FileContent
read_raw(ctx, actor, ReadRaw { repo, rev, path, offset, length }) -> RawFile { stat, offset, length, stream }
```

Budgets (constants in the module): git timeout 10 s per query (the deadline of the call wins when
earlier), raw transfers up to 1 h; search walk `MAX_FIND_VISITED` = 200,000 entries, 20 results by default,
100 at most; last commits `LAST_COMMIT_BUDGET` = 2 s (entries not reached have no `last_commit` and the
status is `incomplete`); text `DEFAULT_TEXT_BYTES` = 64 KiB, `MAX_TEXT_BYTES` = 1 MiB; line ranges need
the file scanned from its start, so they are refused (`lines/too_large`) over `MAX_LINE_SCAN_BYTES` = 16 MiB.

### Last commits and the cache

`code/tree.rs` has one function, `lookup_last_commits(ctx, LastCommitQuery { repo, commit, dir, tree,
names })`, through which every last-commit lookup goes. The cache of E07.6 is inserted there (key: repository,
directory tree id or commit, directory path, name).

### File content

`read_file` returns a `FileContent` whose `kind` tells what the path is:

| `kind` | Meaning |
|---|---|
| `text` | `text`, `encoding`, `start_line`/`end_line`, `total_lines`, `truncated`, `next_line` |
| `binary` | a NUL byte in the first 8,000 bytes, or more than 10 % replacement characters; use `read_raw` |
| `symlink` | `symlink_target` |
| `submodule` | `id` is the commit in the other repository |
| `lfs_pointer` | `lfs { oid, size }`; the content is on an LFS server |

Encodings: UTF-8, UTF-8 with BOM (removed), UTF-16 LE/BE with BOM (decoded), `utf8_lossy` for text that is
not valid UTF-8 and not binary (Latin-1 and the like, with replacement characters). A directory is
`Invalid path/not_a_file` (use `stat_path` to find out first). Files up to 1 MiB are read whole, so
`total_lines` is known; a larger file without a range returns a prefix (`total_lines` absent,
`truncated`, `next_line` to continue with a range). With a range the lines are counted from the file's
start, the byte cap applies to the returned lines (cut at a line boundary; a single longer line is cut inside
and has no `next_line`), and a range after the last line is `lines/out_of_range`.

`read_raw` streams bytes for files only (a directory, submodule or symbolic link is `not_a_file`; use
`read_file` to see what they are). `offset` past the end is `offset/out_of_range`.

## Code search (E07.5)

`RepoStorage::search_code(id, SearchCode, deadline) -> SearchResult` wraps the library's `grep` on the tree
of a commit; `cove_core::code::search_code(ctx, actor, SearchCode) -> SearchResults` is the service.

```rust
// cove_core::code
search_code(ctx, actor, SearchCode { repo, rev, query, mode: Fixed|Regex, case_sensitive, whole_word, under,
    include: Vec<String>, exclude: Vec<String>, context, max_matches, max_files, max_bytes, cursor }) -> SearchResults
// SearchResults { revision, files: Vec<SearchFile { path, lines: Vec<SearchLine { line, text, is_match, column,
//     truncated }>, matches }>, matches, binary_files, complete, status: SearchStatus, next_cursor }
// SearchStatus: Complete | MatchLimit | FileLimit | ByteLimit | TimeBudget
```

- Patterns: `Fixed` (plain text) or `Regex` (rgit's Perl mode, the Rust `regex` syntax: linear time, no
  look-around or back-references). A regex that does not compile is `Invalid query/invalid`. Case is
  insensitive unless `case_sensitive`; `whole_word` adds word boundaries. A query is one line, 1,024 bytes.
- Path filters: `under` (a directory) and glob lists `include` / `exclude` (at most 20 globs of 256 bytes).
  A glob without `/` matches the file name at any depth (`*.rs`), one with `/` is relative to `under`
  (`src/**/*.rs`); `**`, `*`, `?`, `[..]` as in git's `glob` pathspec. They become library pathspecs, so
  excluded directories are not read.
- Context: `context` lines before and after each match (at most 10), marked `is_match: false`.
- Caps, so a result fits a model's context: `max_matches` (default 50, at most 200), `max_files` (default
  the number of matches, at most 50), `max_bytes` for the text of all lines (default 32 KiB, at most 256 KiB;
  the first line is always returned) and 500 bytes per line (`truncated`). A cap stops the search only
  when more exists; `status` and `complete` say why it ended. `TimeBudget`: `SEARCH_BUDGET` = 5 s, checked
  between files; the hard deadline of the call (10 s, or the MCP call's) cancels through `Cancel` and is
  `DeadlineExceeded`.
- Binary files (NUL in the first 8,000 bytes) are not searched by line; the ones that contain the query
  are listed in `binary_files` (at most 100). Symbolic links and submodules are not searched.
- Cursor: `Cursor("search", (commit, path, line))`; the commit pins the revision (`rev` is ignored with a
  cursor), lines up to `line` of `path` are done (`u64::MAX`: the whole file). A time stop that returned no
  file has no cursor: narrow the search instead.
- Errors: `Invalid` on `query`, `revision`, `path`, `include`/`exclude`, `context`, `max_matches`,
  `max_files`, `max_bytes`, `cursor`.

rgit gaps (worked around in `code/grep.rs`, not reimplemented): (1) the grep iterator yields only files
**with** matches, so there is no "searched up to here" position after files without matches; (2) it cannot
start at a path, so resuming searches the files before the cursor again (cheap in result size, not in
time); (3) there is no time budget in `GrepOptions` (only `Cancel`), so the budget is checked between files
and one huge file runs until the deadline; (4) no cap on files or bytes (counted here; `max_count` is per
file and is passed as `max_matches + 1`); (5) globs are lenient (a malformed `[a` matches nothing, it is no
error). A trigram index (E16.2) is the answer for repeated searches in large repositories.

## Tests

`cargo test -p cove-git --lib code` (revisions with slashes, short ids, annotated tags, pages with
divergence, directory kinds and cursors, last commits and an exhausted budget, fuzzy search, every file kind,
streams, a stalled consumer, a 1 GiB blob; `code::grep`: patterns, case, path filters, context, resumption,
caps, time budget, deadline), `cargo test -p cove-core --lib tests::code` (permission checks
of every service, validation, pagination, each content kind; `tests::code_search` for the search).
Budget `code.search` (`cargo test -p cove-test --test budgets code_search`): a full read of the tree, a capped
search and the page after it on the reference repository.

## Resources (E03.11)

`cove_core::code::resource` owns the `cove://{owner}/{repo}/{ref}/{+path}{?lines,cursor}` URIs
(`resource_uri`, `parse_resource_uri`) and `read_resource` / `list_repository_resources`. The ref is
percent-encoded (`feature%2Fx`), the path keeps its slashes. Files read as text (cut at 256 KiB), binary
files up to 1 MiB as base64 blobs, links/submodules/LFS pointers as a one-line description, directories as a
page with `next_uri`. `cove-mcp` (`resources.rs`) only maps these to `resources/list`,
`resources/templates/list` and `resources/read`; unknown things are `-32002`, bad URIs `-32602`.
Tools add links through `ToolOutput::links` (`get_repository` links the default-branch root).
`resources/directory/read` belongs to rmcp's skills extension and is not served.
