# Reading code (E07.1, E07.2)

Read-only queries on a repository at a revision: resolve a name to a commit, list branches and tags, list
a directory, find files, read file content. Two layers:

- `cove_git::code` (`crates/cove-git/src/code/`): typed operations on `RepoStorage`, built on the
  executor (bounded blocking pool, `Deadline`, `Cancel`). Types of `cove-git` only; no ferabido type leaks.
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
- An annotated tag's list entry also has `annotation: Option<TagAnnotation { message, truncated, tagger, tagger_time }>`
  (E07.25: read from the tag object, message cut at 2 KiB, a PGP or SSH signature block removed).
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
100 at most; last commits through the cache (`last_commits.quick_budget_ms`, entries not reached have no `last_commit`
and the status is `incomplete`); text `DEFAULT_TEXT_BYTES` = 64 KiB, `MAX_TEXT_BYTES` = 1 MiB; line ranges need
the file scanned from its start, so they are refused (`lines/too_large`) over `MAX_LINE_SCAN_BYTES` = 16 MiB.

### Last commits and the cache

`code/tree.rs` has one function, `lookup_last_commits(ctx, LastCommitQuery { repo, commit, dir, names })`,
through which every last-commit lookup goes. It asks the last-commit cache
(`cove_core::last_commits::last_commits_for_dir`, docs/dev/code-cache.md: a hit, a copy of the parent's
map, or one walk with `last_commits.quick_budget_ms` and a job for the rest) for commit ids, then reads
the summaries of the commits it found in one batch (`RepoStorage::commit_heads`, no walk). Entries the walk
did not reach have no `last_commit` and the status is `incomplete`; a later listing is served from the
cache when the job has finished. The budget of a listing is therefore the cache policy's, no longer a
constant of this module.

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

- Patterns: `Fixed` (plain text) or `Regex` (ferabido's Perl mode, the Rust `regex` syntax: linear time, no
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

ferabido gaps (worked around in `code/grep.rs`, not reimplemented): (1) the grep iterator yields only files
**with** matches, so there is no "searched up to here" position after files without matches; (2) it cannot
start at a path, so resuming searches the files before the cursor again (cheap in result size, not in
time); (3) there is no time budget in `GrepOptions` (only `Cancel`), so the budget is checked between files
and one huge file runs until the deadline; (4) no cap on files or bytes (counted here; `max_count` is per
file and is passed as `max_matches + 1`); (5) globs are lenient (a malformed `[a` matches nothing, it is no
error). A trigram index (E16.2) is the answer for repeated searches in large repositories.
## History, commit details, counts and blame (E07.3)

`cove_git::code` (`history.rs`, `blame.rs`): `log(id, LogQuery, deadline) -> CommitLog`,
`count_commits(id, CountCommits, deadline) -> CommitCount`, `commit_details(id, GetCommit, deadline) ->
CommitDetails`, `commit_heads(id, ids, deadline) -> Vec<CommitHead>`, `blame(id, Blame, deadline) ->
BlameResult`. New `GitError`s: `InvalidCursor`, `TooLarge`, `InvalidIgnoreRevs`, `LineRange`,
`NoMergeBase`.

```rust
// cove_core::code
list_commits(ctx, actor, ListCommits { repo, rev, exclude, path, follow, author, message, first_parent,
                                       with_total, page }) -> CommitList { start, path, commits: Page<Commit>, total }
get_commit(ctx, actor, GetCommit { repo, rev, containing }) -> CommitDetails
count_commits(ctx, actor, CountCommits { repo, rev, exclude, path }) -> CommitCount { commit, count: Option<u64>, cached }
blame_file(ctx, actor, BlameFile { repo, rev, path, start_line, end_line, ignore_revs, ignore_revs_file,
                                   ignore_whitespace, detect_moves, first_parent }) -> Blame
```

### The log cursor: no counting, no skipping

A cursor is **the state of the walk**, not a number. `git log` visits commits newest committer date first
with a queue of commits it has reached; a page ends with the queue in some state and the cursor holds it
(`LogResume`): the *frontier* (the queue, as commit ids), the commits whose history is excluded (`^x` of a
range), the commits with the date of the last shown commit that were shown already (`seen`), and the path
being followed. The next page is an ordinary library walk that starts at the frontier, so page 1,000 costs
what page 1 costs and nothing counts the history. How the frontier is derived (`history.rs` module docs):

- the queue after the last shown commit `E` = (previous frontier plus the parents of the shown commits)
  minus the shown commits, restricted to commits not newer than `E` (a newer one was taken off the queue
  before `E`);
- a newer commit that was walked past (a filter hid it) is replaced by its followed parents until every
  member is not newer than `E`; with a path filter a merge is followed through its first parent that has
  the same entry at the path, as git does; at most 50,000 commits are examined for this;
- commits with the date of `E` that were shown are skipped when met again (`seen`, at most 256).

The cursor is encoded by `cove_core` together with a fingerprint of the request (repository, revision,
exclusions, path, follow, filters, first-parent); a cursor used with another request is `Invalid` on
`cursor`, so is one whose commits do not exist. Ordering among commits with the same date is the walk's and
is kept across pages (tested against the unpaged log for merges and for many commits with one date). Known
limits: a clock that runs backwards (a parent newer than its child) can show a commit twice or out of
place across a page boundary; the frontier is cut at 256 commits (a history with more open lines than that
at one point loses the rest); with a path filter, a long stretch without a matching commit is walked again
by the page that ends before it (bounded by the deadline).

Filters: `path` is literal (no globbing) and may be a file or a directory; `author` and `message` are
case-insensitive substring matches (`Name <email>` of the author; a line of the message); `first_parent`.
`follow` (file paths only, needs `path`): when the walk has shown the commit that added the file, the page
looks for a rename source with the library's diff (one tree comparison with rename detection) and goes on
under the old name; `CommitList::path` tells the name the page ended with. The library has no `--follow`;
this is the usual approximation (renames at the point the file appears, not copies, not across merges that
rename on a side branch). `with_total` adds the number of commits (see below; not with author or message
filters).

### Commit authors as users

`users::commit_authors(ctx, actor, &[email]) -> Vec<CommitAuthor { email, user, display_name }>` maps the
addresses of a page of commits to accounts in one batch (`cove_store::mail::verified_names`, 200 addresses a
query, at most 500 per call): only **verified** addresses of **active** accounts count, case-insensitive; the
others are left out. Any actor may ask. The commit list page uses it to link authors.

### Commit counts

`count_commits` uses the library's count (a bitmap or the commit-graph when the repository has them, else a
walk) with a 5 s budget; a count that takes longer is `count: None`, never an error. Counts without
exclusions are cached forever per `(repository, commit, path)` in `commit_count_cache` (migration `0061`,
`cove_store::commit_counts`; at most 200,000 rows, the oldest are deleted first; rows go with their
repository). A range (`exclude`) is not cached.

### Commit details

`get_commit` returns the whole message (cut at 256 KiB, `message_truncated`), the parents in short form
and, on request, the branches then tags that contain the commit: at most 20 reported and 500 references
looked at (`containing_truncated` says a limit stopped the search); each check is one `is_ancestor`.

### Blame

`blame_file` reads the file at the revision (at most 16 MiB; `path/too_large`), blames **only the lines of
the range** and returns hunks (runs of lines of one commit, with the commit's path, boundary, ignored and
unblamable marks), the text of the lines, and the commits the hunks name in short form. A call returns at
most 2,000 lines (default window 200); `next_line` continues. Ignored revisions come from `ignore_revs`
(at most 100 ids) and/or `ignore_revs_file`, a path **inside the repository at the revision**
(`.git-blame-ignore-revs`: one id per line, `#` starts a comment); anything unreadable or not an id is
`Invalid ignore_revs`. Renames are followed (the library's blame), `detect_moves` and `ignore_whitespace`
map to its `-M` and `-w`.

## Diffs and comparisons (E07.4)

One structured diff model for every interface: `cove_core::code::{get_diff, compare}` return a `Diff` (and
`compare` a `Comparison` around it); the typed operation underneath is `cove_git::code::RepoStorage::diff`
with `DiffRequest`/`DiffResult`.

```rust
// cove_core::code
get_diff(ctx, actor, GetDiff { repo, rev, parent, view: DiffView }) -> Diff
compare(ctx, actor, Compare { repo, base, head, mode: TwoDot | ThreeDot, view: DiffView, commits, with_counts })
    -> Comparison { base, head, mode, merge_base, ahead, behind, commits: Page<Commit>, diff: Diff }
// Diff { old, new, merge_base, totals: Option<DiffTotals>, files: Page<DiffFile>, rename_limit_needed }
// DiffView { paths, renames, copies, whitespace, ignore_blank_lines, context, detail, files, max_lines, totals, cursor }
```

- **Sides.** `get_diff` compares a commit with its first parent (`parent` picks another; a root commit
  compares with the empty tree; merge commits are shown against one parent, not as a combined diff).
  `compare` with `TwoDot` is the diff of the two trees (`git diff base head`); with `ThreeDot` it is what
  `head` did since the merge base (`git diff base...head`; unrelated histories are
  `Invalid base/no_merge_base`). `Comparison::commits` is `head` minus `base` (newest first, 20 by default,
  at most 100; `list_commits` with `rev: head, exclude: [base]` pages on), `ahead`/`behind` count both
  ways when asked, `merge_base` is given in both forms.
- **Files first, content for the page only.** The library compares the two trees (renames and copies
  detected, inexact detection is skipped above the library's rename limit: `rename_limit_needed`) without
  reading file content. Content is read for the files of the returned page only, so a diff of 5,000 files
  is 5,000 small entries in memory and one page of patches. `DiffTotals` (files per status, lines added and
  removed, binary files) is counted file by file within 3 s; `counted_files < files` (`complete: false`)
  says it ran out.
- **Detail.** `DiffDetail::Stats` (the default: "statistics before patches": status, modes, ids, line
  counts, rename source and similarity, binary flag), `Hunks` (and the hunks with their lines),
  `IntraLine` (and, for a deleted line that pairs with an added one inside a block, the changed part as
  `(start, end)` in characters; pairs that share less than a quarter of the shorter line are rewrites and
  are not marked). Binary files have no hunks. Modes are strings (`100644`, `100755`, `120000`,
  `160000`).
- **Limits and cursors.** A page has at most `files` files (50, max 300) and `max_lines` diff lines (2,000,
  max 20,000; every page has at least one file and one hunk). The cursor is the new path of the first file
  not returned and the index of the first hunk of it not returned, so a file with hundreds of hunks is
  paged by hunk (`first_hunk`, `hunks_truncated`). A hunk over 1,000 lines is cut (`truncated`). The
  cursor holds the two commits (a branch that moves meanwhile does not change the diff being read) and a
  fingerprint of the options of the first request; another option makes it `Invalid cursor`.
- **Options.** `paths` (at most 20, literal, files or directories), `renames` (default on), `copies`,
  `whitespace` (`Exact`, `IgnoreAll`, `IgnoreChange`, `IgnoreAtEol`), `ignore_blank_lines`, `context`
  (3, max 25). A file whose differences are all ignored by the white space options is left out of the
  list and the totals.

Tests: `cargo test -p cove-git --lib tests_diff` (every kind of change, parents, root commit, stats only,
paths, intra-line marks, white space, two-/three-dot, paging by files and by hunks, hunk cut, 5,000 files
page by page, totals budget) and `cargo test -p cove-core --lib tests::code_diff` (permissions, cursors
tied to commits and options, validation, comparisons with commits and counts). The budget `code.diff`
compares the model with `git diff` on the reference repository (see `docs/dev/budgets.md`).

## Tests

`cargo test -p cove-git --lib code` (`tests_history`: paging equals the unpaged log for linear, merged, equal-date and filtered histories, renames, counts, details, blame) (revisions with slashes, short ids, annotated tags, pages with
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

## MCP toolset `code` (E07.7)

`crates/cove-mcp/src/tools/code.rs`: `list_branches`, `list_tags`, `list_directory`, `find_files`,
`read_file`, `search_code`, `list_commits`, `get_commit`, `get_diff`, `compare_refs`, `blame_file`; the
reference is generated ([tools.md](../mcp/tools.md)). The tools only map arguments and results; every rule
stays in `cove_core::code`. The toolset is **not on by default** (design.md: the default list has a token
budget; eleven tools would use most of it): clients connect with `?toolsets=code` or `enable_toolset`.
`count_commits` has no tool: `list_commits` with `with_total` returns the number. `resolve_revision` and
`stat_path` have none either (`list_*`, `get_commit`, and every result's `revision.commit` cover them).

Sized for a model's context:

- Small defaults: a file read is 12 KiB (16 KiB at most) with `start_line`/`end_line` and `next_line`; a
  search returns 30 matches within 12 KiB; a page of commits is 20; blame covers 100 lines (300 at most).
- `get_diff` and `compare_refs` return statistics first (`detail: stats`, 30 files per page); patches come
  with `detail: patch`, best narrowed with `paths`, 10 files and 400 lines per page, continued by
  `next_cursor` (the service pages by file and by hunk). Totals come on the first page.
- `fit` (in `code.rs`): a result over the output budget is asked for again with a smaller page or byte
  limit (at most three more times) and marked `truncated`; the cursor continues right after what is
  returned. Blame drops hunks from the end itself and sets `next_line`. Lists that map one to one
  (`list_branches`, `list_tags`) use `ToolCall::page`.
- Every result that has more says how in `hint` (next cursor, line to continue at, narrower query).
- Text blocks are one `Untrusted` value each, in familiar shapes: search `line:text` / `line-text`, diff
  hunks as unified diff lines, blamed lines per hunk. Commit authors and summaries are `Untrusted`; paths,
  branch and tag names are not.
- Results link to the directory, file(s) or commit tree they are about (`cove://owner/repo/<commit>/path`,
  pinned to the commit read, up to five links).
- Errors keep the service's codes; `revision` is renamed `rev` (`lines` `start_line`), and unknown paths,
  directories read as files and bad cursors get a message that names the tool to use instead.

Tests: `cargo test -p cove-mcp --test code_tools` (each tool, errors, paging, private repositories) and the
scripted exploration `cargo test -p cove-test --test mcp_code_exploration` (budget `mcp.code_exploration`,
docs/dev/budgets.md).

## Language statistics (E07.19)

`cove_core::languages` (`crates/cove-core/src/languages/`), `cove_git::code::scan_files`, migration `0065`.

- **Job** `languages.compute` (`languages::JOB`, handler `languages::run_job`, registered in
  `ferabido_cove::jobs::registry`): resolves `refs/heads/<default branch>`, returns when the stored commit is that
  tip, else walks the tree (`RepoStorage::scan_files`: every regular file with its size and the
  `linguist-vendored`, `-generated`, `-documentation`, `-detectable` and `-language` attributes, read from the
  `.gitattributes` files of **that commit's tree**, never from the machine; at most `MAX_ENTRIES` = 500,000
  entries, 120 s) and stores the shares. After storing it looks at the tip again (a push that came while the job
  ran queued nothing, the job is unique), at most three rounds. Jobs queue unique per repository.
- **Trigger**: `LanguageTracker` (a task subscriber of the event bus, registered in `ferabido-cove`'s `app.rs` like the
  notifier) queues the job on `RepositoryPushed` when the push touched the default branch (or set it), and on
  every `RepositoryUpdated` (which covers a changed default branch; with the same tip the job is a no-op).
- **Detection** (`languages/table.rs`): a table of about 70 languages by whole file name, then extension (case
  insensitive); no content heuristics. Only programming and markup languages count, data and prose (JSON, YAML,
  Markdown, text) only with `linguist-detectable` or `linguist-language`. Vendored (`node_modules`, `vendor`,
  `third_party`, ...), generated (lock files, `*.min.js`, `*.pb.go`, ...) and documentation (`docs`, `examples`, ...)
  files do not count by default; attributes override the defaults in both directions (`-attr`, `attr=false`).
  Bytes are blob sizes; links and submodules are not files.
- **Storage**: JSON text in `repositories.languages` (`LanguageStats { commit, branch, computed_at, truncated,
  languages: [LanguageShare { name, color, bytes, files }] }`, largest first, at most 30), so it comes with the row
  every repository read already makes: no extra query on any page. Empty until computed.
- **Summary**: `Repository::languages: Option<LanguageStats>` (also in lists); MCP `get_repository` and
  `list_repositories` show up to 8 as `languages: [{name, percent, bytes}]` (absent until computed).
  `languages::get_languages` returns the stats of one repository.
- **Web**: `code_pages::languages::language_bar(Option<&LanguageStats>) -> String` renders the bar and legend (inline
  SVG with presentation attributes, `css/languages.css`); `RepoHeader::languages` carries the stats; `tree.rs` renders the bar in a box on the repository home (not on directory pages), and the stats' commit is part of `page_key`, so the ETag changes when they do.
- Tests: `cargo test -p cove-core --lib languages`, `cargo test -p cove-git --lib scanning_files`,
  `cargo test -p cove-test --test languages` (push, job, MCP, no job for other branches).
