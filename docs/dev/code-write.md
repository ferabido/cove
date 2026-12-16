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

## Protection hook (for M17)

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
