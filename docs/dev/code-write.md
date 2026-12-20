# Writing code (E07.8 to E07.12)

Services that change the git data of a repository: commits of several files, branches and tags, the first
commit of a new repository, patches. Two layers, next to the read side described in [code.md](code.md):

- `cove_git::write` (`crates/cove-git/src/write/`): typed operations on `RepoStorage`, built on the executor
  (bounded blocking pool, `Deadline`, `Cancel`). They use the library's tree editor, `commit_tree` and
  reference transactions with an expected old value; nothing touches a work tree or an index and no program
  starts. Failures the caller can act on are a `WriteError`; infrastructure failures are `WriteError::Git`.
- `cove_core::code_write` (`crates/cove-core/src/code_write/`): services `fn(&Ctx, &Actor, input) -> Result<_, Error>`.
  They check write access, validate, ask the protection hook, run the typed operation and record the change
  like a push.

## What every writing service does

1. **Access**: `repos::repository_for_git(.., write = true)`, the decision a push gets (private repository:
   `NotFound`; read-only access, a token without `write:repository` or a read-only token: `Forbidden`;
   archived: `Conflict repository_archived`). The actor must be a user (or `System`); a deploy key pushes with
   git and cannot commit through a service.
2. **Validation**: all fields at once (`Invalid`, field names of the input, `files[3].path` for list items).
3. **Protection hook** (`RefProtection`, see below).
4. **Git work** with `library_deadline(30 s)`.
5. **Record like a push**: `git_receive::ReceiveHooks::record` stores the push time, size and "not empty",
   sets the default branch when the first branch of an empty repository is made, and publishes
   `Event::RepositoryPushed` with the changed references (old and new id), the actor being the author. A
   failure of this step is logged, not returned: the reference changed already.

## Protection (E11.16) and the hook

Every direct reference change first goes through the built-in rules (`protection::check_ref_change`, see
[protection.md](protection.md)), then through the hook below.

`cove_core::code_write::RefProtection` is an object-safe async trait on the context:
`fn check(&self, ctx, &ProtectionRequest) -> BoxFuture<Result<(), Error>>`. The request has the repository id,
the actor, the full reference name, the `RefChange` (`Create`, `Update`, `Delete`, `Rename`), the target
name of a rename and the paths a commit touches. The default is `AllowAll`; M17 sets its own with
`CtxBuilder::ref_protection`. A denial is the `Error` the hook returns (normally `Forbidden`) and happens
before anything is written. The pre-receive hook of pushes (`git_receive.rs`) has its own extension point;
both are filled by the same rule evaluation.

## Identity

`code_write::commit_identity` decides the author, the committer and the time of a commit: the display name
(user name when empty) and the primary e-mail address of the user, time from the context's clock, offset 0.
Characters git refuses in an identity (`<`, `>`, line breaks, NUL) are removed. There is no "hide my e-mail
address" setting yet; when it exists, the no-reply address is substituted in this one function. `System`
commits as the instance name with `noreply@localhost`.

## Commit service (E07.8)

`commit_files(ctx, actor, CommitFiles) -> CommitOutcome`.

```text
CommitFiles { repo, branch, create_branch, start, expected_tip, files: Vec<FileOp>, message, signoff, allow_empty }
FileOp::Write  { path, content: Text | Base64, mode: Option<Regular|Executable|Symlink>, expect }
FileOp::Delete { path, expect }
FileOp::Move   { from, to, content: Option<..>, mode, expect }      // expect applies to `from`
ExpectedFile   = Any | Absent | Blob(hex)
CommitOutcome  = Committed(CommitResult) | Conflicts(Vec<PathConflict>)
```

- **Branch**: an existing one, or `create_branch` (it must not exist: `Conflict branch_exists`), starting at
  `start` (default: the default branch; none in a repository without commits, which gives a root commit). In
  a repository without commits the branch is created implicitly.
- **Concurrency**: `expected_tip` (the commit the caller read) is checked against the branch; a branch
  elsewhere is `Conflict branch_changed`. Per file, `expect` protects the content: `Absent` is a create,
  `Blob(id)` an update, delete or move of exactly that blob. All expectations are checked against the
  tree of the base commit and **all** violations are returned together (`PathConflict { path, reason,
  actual_blob }`, reasons `invalid_path`, `duplicate`, `already_exists`, `not_found`, `changed`, `not_a_file`,
  `parent_not_a_directory`); nothing is written then. The branch moves with a transaction whose expected old
  value is the tip the tree was built on. Without `expected_tip`, a lost race is retried (up to 4 times,
  re-reading the tip and re-checking the files); with it the loser gets `branch_changed`.
- **Message**: cleaned like `git commit -m` (`--cleanup=whitespace`) by `write::finish_message`; `signoff`
  adds `Signed-off-by: Name <email>` of the committer, in the last paragraph when that holds trailers.
- **Modes**: an update keeps the mode of the existing file unless `mode` is given; a new file is regular. A
  directory or submodule in the way is `not_a_file`; only files are deleted and moved. `.git` components
  (any case), empty components, `.`, `..`, NUL and paths over 4096 bytes are `invalid_path`.
- **Limits**: 1,000 paths, 16 MiB per file, 64 MiB per commit (decoded), message 64 KiB.
- An empty change is `Conflict nothing_to_commit` unless `allow_empty`.

### Tests

`cargo test -p cove-git --test write_commit`: differential tests with the git program as client (SHA-1 and
SHA-256): the same changes made with `git rm`, `git mv`, `git add`, `git commit -m` give the same tree **and
the same commit id** (fixed identity and time); also `-s`, a new branch, every conflict kind, expected blob
and tip, eight concurrent commits (all land) and six based on one tip (exactly one wins), root commits.
`cargo test -p cove-core --lib tests::code_write`: access matrix, validation, events like a push, first
commit of an empty repository, identity, conflicts, the protection hook.

## Branches and tags (E07.9)

```text
create_branch(CreateBranch { repo, name, start })                       // start default: the default branch
rename_branch(RenameBranch { repo, name, new_name, expected_tip })
delete_branch(DeleteBranch { repo, name, expected_tip })
create_tag(CreateTag { repo, name, target, message })                   // a message makes it annotated
delete_tag(DeleteTag { repo, name, expected })
-> RefResult { kind, action: created|renamed|deleted, name, reference, previous_reference, old, new, commit, annotated }
```

- Every change is a reference transaction with an expected old value (`create` expects the name to be free,
  `delete` expects what the caller read or, without that, what the reference held when the call started). A
  reference that moved is `Conflict reference_changed`; a branch or tag that exists is `branch_exists` /
  `tag_exists`; a name that clashes with another reference (`a` and `a/b`) is `name_conflict`; a missing one
  is `Invalid name/unknown`.
- Names follow the repository rules of branch names (`repos::rules::check_branch`): no `..`, spaces, `~^:?*[`,
  leading `-` or `.`, `.lock` suffix, `HEAD`.
- **The default branch** cannot be deleted (`Conflict default_branch`; the git layer also refuses to delete the
  branch `HEAD` points at). Renaming it needs admin access, moves `HEAD` and stores the new default branch
  (`Event::RepositoryUpdated`). The library cannot move `HEAD` and delete its target in one transaction, so
  that rename is two transactions (create the new branch and point `HEAD` at it, then delete the old one,
  undoing the first when the second fails).
- A rename is one transaction (create the new name, delete the old one with the old tip as expected value);
  it does not carry a reflog or `branch.<name>.*` settings, the forge keeps none.
- An **annotated tag** is written by a handle whose environment carries the actor as committer
  (`GIT_COMMITTER_NAME`, `_EMAIL`, `_DATE`), so the tagger is the acting user and the time the clock's; the
  message is cleaned as `git tag -m` does. The same tag made with git (same message, tagger and time) has
  the same object id (tested).
- Every service records the change like a push (`RepositoryPushed`; a rename lists two references); the
  protection hook sees `Create`, `Delete` and `Rename` (with the new name as `target`).
- Tests: `cargo test -p cove-git --test write_refs` (refs compared with `git for-each-ref`, tags with git's
  own, SHA-1 and SHA-256, eight racing creators/deleters), `cargo test -p cove-core --lib tests::code_write`.

## Repository initialization (E07.10)

`initialize_repository(ctx, actor, InitializeRepository { repo, readme, gitignore: Vec<name>, license: Option<spdx>,
copyright_holder, default_branch, message }) -> InitializeResult { commit, files }` makes the first commit of
a repository without commits through [`commit_files`](#commit-service-e078) (so it is a root commit on the
default branch, authored by the actor and recorded as the first push). `init_templates()` lists the names.

- Creating a repository stays `repos::create_repository` (E05.2); the new-repository form calls both. The
  repository must be empty (checked on the disk, not the flag): `Conflict not_empty`. At least one of README,
  `.gitignore` or license is needed (`Invalid readme/required`).
- `README.md` is `# <name>` and the description. `.gitignore` joins the named templates (headed
  `# --- Name ---` when there are several). `LICENSE` is the template with `{year}` (UTC year of the clock)
  and `{holder}` (`copyright_holder`, else the acting user's name) filled in.
- A `default_branch` different from the repository's changes that setting first (`update_repository`, so it
  needs admin access) and starts the commit on that branch.
- Templates are embedded files in `crates/cove-core/src/code_write/templates/`. **Licenses** (SPDX ids):
  `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `CC0-1.0`, `ISC`, `MIT`, `MPL-2.0`, `Unlicense`. The copyleft
  families (GPL, LGPL, AGPL) are left out on purpose (the project does not take them in, `deny.toml`); the four
  long texts are the SPDX list's verbatim texts, listed in `THIRD-PARTY-NOTICES.md`. **`.gitignore`**: `C`,
  `C++`, `CSharp`, `Go`, `Godot`, `Java`, `JetBrains`, `Linux`, `Node`, `Python`, `Rust`, `Unity`,
  `VisualStudioCode`, `Windows`, `macOS` (short, written for this project). Names match without regard to case.
- Tests: `cargo test -p cove-git --test write_commit the_first_commit_of_a_new_repository` (the same
  three files committed with git into a SHA-1 and a SHA-256 repository give the same commit id);
  `cargo test -p cove-core --lib code_write` (`the_first_commit_has_readme_gitignore_and_license...` for
  both hash algorithms through the service, validation, access, joined templates).

## Patch application (E07.11)

`check_patch(CheckPatch { repo, revision, patch, strip, three_way }) -> PatchReport` (dry run) and
`apply_patch(ApplyPatch { repo, patch, branch, create_branch, start, expected_tip, message, signoff, strip,
three_way, allow_partial, allow_empty }) -> PatchOutcome::{Applied { commit, report }, Rejected { report }}`.

- The engine is the library's `Repository::apply_to_tree` on the tree of the branch's tip (no work tree, no
  index). The commit goes through the same `commit_onto` step as `commit_files` (branch creation, expected
  tip, retries, compare-and-swap of the reference), so the branch errors are the same.
- A report lists per file `old_path`, `path` (absent for a created or deleted file) and a `state`:
  `applied`, `merged`, `conflicted` (three-way), `rejected { hunks: [{ number, old_start, text }] }` or
  `failed { reason }` (file missing, exists, differs).
- Without `allow_partial` a patch with any rejected hunk is `Rejected`: nothing is written, the report comes
  from a second pass in reject mode, so it names every hunk, not only the first. With `allow_partial` the
  applying hunks are committed and the report tells the rest. The dry run always uses reject mode.
- `strip` defaults to one component (`a/`, `b/`); a mailbox of several patches is not accepted. `three_way`
  needs the preimage blobs of the `index` lines in the repository.
- Tests: `cargo test -p cove-git --test write_patch` (corpus made by `git diff -M --binary`: edit, create,
  delete, rename with edit, mode change, several hunks; same commit id as `git apply --index` for SHA-1 and
  SHA-256; rejects per hunk; stale tip) and `cargo test -p cove-core --lib tests::code_write`.

## MCP tools (E07.12)

Toolset `code_write` (off by default; `crates/cove-mcp/src/tools/code_write.rs`; reference in
`docs/mcp/tools.md`): `commit_files`, `apply_patch`, `create_branch`, `delete_branch`, `create_tag`,
`delete_tag`. All need the `write:repository` scope and write access to the repository (a token without the
scope does not even see them).

- Data outcomes are normal results with a `status`: `commit_files` is `committed` or `conflict` (every
  path that does not fit, with `reason` and `actual_blob`); `apply_patch` is `committed`, `rejected` (per
  file and hunk) or `checked` (`dry_run`). Reference-level problems are errors with a `conflict` code
  (`branch_changed`, `reference_changed`, `branch_exists`, `tag_exists`, `name_conflict`, `default_branch`,
  `nothing_to_commit`), each with advice for the model.
- Every result names the new commit (or tag object) and the full reference.
- Destructive tools (`delete_branch`, `delete_tag`) take a required `confirm` naming the target as
  `owner/name:ref` (repository without regard to case, reference name exactly); a mismatch is `invalid` on
  `confirm`. `expected_tip` / `expected` make a delete refuse when the reference moved.
- `expected_tip` is for committing to an *existing* branch; with `create_branch` it is meaningless.
- Tests: `cargo test -p cove-mcp --test code_write_tools` (a bug fixed through `commit_files` and through
  `apply_patch` gives the tree git makes; branches and tags seen by git; access and scope).

## Web editor, uploads and initialization (E07.28 to E07.30)

The pages in `crates/cove-web/src/code_pages/edit.rs` are plain forms over [`commit_files`]; they hold no rule.

| URL (`{ref}` and `{path}` as in `/src/`) | Page |
|---|---|
| `/{owner}/{repo}/_edit/branch/{ref}/{path}` | editor; commits with `ExpectedFile::Blob` of the blob that was read |
| `/{owner}/{repo}/_new/branch/{ref}/{dir}` | new file at a typed path (`ExpectedFile::Absent`) |
| `/{owner}/{repo}/_upload/branch/{ref}/{dir}` | `multipart/form-data` (CSRF token in the query of the action), one `FileOp::Write` with `FileData::Bytes` per file, directory parts of file names dropped |
| `/{owner}/{repo}/_delete/...`, `/_rename/...` | confirmation and `FileOp::Delete` / `FileOp::Move` |

- Only branches change; the viewer needs write access and the repository must not be archived (403 otherwise,
  and the buttons are not shown). The service decides again, including the protected-branch rules.
- Every form has the commit part (message, description) and the choice **direct** or **new branch**. A new
  branch is made from the branch of the URL (`create_branch` with `start`), and the page leads to
  `/compare/{branch}...{new}` where the pull request is opened. A refused direct commit shows the service's
  error and suggests the new branch.
- A browser posts text areas with `\r\n`; [`match_line_endings`] gives the file its own endings back. Only
  UTF-8 text up to 512 KiB is edited; other files show why not.
- Conflicts (`CommitOutcome::Conflicts`) are shown per path with the typed text kept (422).
- The editor is **CodeMirror 6**, vendored as `assets/vendor/codemirror.js` (about 770 KB, 270 KB gzipped),
  loaded with a dynamic `import()` by `js/code-editor.js` only on the editor pages; it is outside the 20 KB
  script budget (which counts `js/` only). Rebuild with `scripts/vendor/codemirror/build.sh` (needs node and
  network; `cargo build` does not). Without script the text area submits as it is. The Markdown preview uses
  the comment editor's `/-/preview`; the preview of changes is a line diff computed in the script
  (`diffLines`), since ferabido-lib exposes no diff of two buffers.
- **Initialization options** (E07.30): the new repository form has README, `.gitignore` templates and license;
  `code_write::create_initialized_repository` creates the repository and its first commit (options are
  validated first; a failing commit deletes the new repository). The REST `auto_init` uses the same service.
