//! Writing a wiki: create or change a page, rename, delete, add a file. Every change is one commit of the
//! wiki repository with the actor as author.

use cove_git::write::{ConflictKind, Expect, FileChange, Identity, NewBranch, WriteError};
use cove_git::{InitRepository, ObjectFormat};
use cove_store::ids::RepoId;

use super::names;
use super::read::{asset_type, read_page};
use super::{
    DEFAULT_BRANCH, MAX_ASSET_BYTES, MAX_PAGE_BYTES, WikiPage, authorize_write, codes, git_error, key,
    message_or,
};
use crate::actor::Actor;
use crate::code_write::commit_identity;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, codes as base_codes};
use crate::events::{Event, WikiChange, WikiChangeKind};
use crate::repos::RepoRef;

/// Serializes the creation of wiki repositories, so two first writes do not trash each other's work.
static CREATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How [`write_page`] treats an existing page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WriteMode {
    /// The page must not exist (`Conflict page_exists`).
    Create,
    /// The page must exist (`NotFound`).
    Update,
    /// Create the page or replace it.
    #[default]
    Upsert,
}

/// Input of [`write_page`].
#[derive(Clone, Debug)]
pub struct WritePage {
    /// The repository.
    pub repo: RepoRef,
    /// The page name as typed.
    pub name: String,
    /// The Markdown text.
    pub content: String,
    /// The commit message; `Add page 'x'` or `Edit page 'x'` when absent.
    pub message: Option<String>,
    /// The `sha` of the page the text is based on: the write is refused (`page_changed`) when the page is
    /// another blob now. With [`WriteMode::Upsert`] and a missing page nothing is checked.
    pub expected_sha: Option<String>,
    /// Create, update or both.
    pub mode: WriteMode,
}

/// Input of [`rename_page`].
#[derive(Clone, Debug)]
pub struct RenamePage {
    /// The repository.
    pub repo: RepoRef,
    /// The page.
    pub name: String,
    /// The new name.
    pub new_name: String,
    /// The commit message.
    pub message: Option<String>,
    /// The `sha` the caller read.
    pub expected_sha: Option<String>,
}

/// Input of [`delete_page`].
#[derive(Clone, Debug)]
pub struct DeletePage {
    /// The repository.
    pub repo: RepoRef,
    /// The page.
    pub name: String,
    /// The commit message.
    pub message: Option<String>,
    /// The `sha` the caller read.
    pub expected_sha: Option<String>,
}

/// Input of [`upload_asset`].
#[derive(Clone, Debug)]
pub struct UploadAsset {
    /// The repository.
    pub repo: RepoRef,
    /// The path in the wiki (`images/logo.png`).
    pub path: String,
    /// The bytes.
    pub data: Vec<u8>,
    /// The commit message.
    pub message: Option<String>,
}

/// What a write did.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WriteResult {
    /// The page as it is now (for a delete: as it was).
    pub page: WikiPage,
    /// The commit that was made; `None` when the text was the same and nothing was committed.
    pub commit: Option<String>,
}

fn check_sha(sha: &Option<String>) -> Result<(), Error> {
    match sha {
        Some(sha) if !super::is_commit_id(sha) || sha.len() < 40 => {
            Err(Error::invalid("expected_sha", base_codes::INVALID))
        }
        _ => Ok(()),
    }
}

pub(crate) fn expect_of(sha: &Option<String>) -> Expect {
    sha.as_ref()
        .map_or(Expect::Any, |s| Expect::Blob(s.to_ascii_lowercase()))
}

fn name_of(input: &str, field: &'static str) -> Result<String, Error> {
    names::canonical_name(input).map_err(|code| Error::invalid(field, code))
}

/// Makes the wiki repository when it does not exist.
pub(crate) async fn ensure_wiki(ctx: &Ctx, repo: RepoId) -> Result<(), Error> {
    if ctx.repos().exists(key(repo)) {
        return Ok(());
    }
    let _guard = CREATE.lock().await;
    ctx.repos()
        .init_if_missing(
            key(repo),
            InitRepository {
                object_format: ObjectFormat::Sha1,
                default_branch: DEFAULT_BRANCH.to_owned(),
            },
            library_deadline(super::GIT_TIMEOUT),
        )
        .await
        .map_err(|e| git_error(repo, "create a wiki", e))?;
    Ok(())
}

/// One commit of the wiki: creates the repository first, finds the branch (`HEAD`'s), commits. A
/// conflict is mapped by `on_conflict`; the text of an unchanged page is `Ok(None)`.
pub(crate) async fn commit(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    changes: Vec<FileChange>,
    message: String,
) -> Result<Option<cove_git::write::Committed>, WriteFailure> {
    ensure_wiki(ctx, repo).await.map_err(WriteFailure::Error)?;
    let identity: Identity = commit_identity(ctx, actor).await.map_err(WriteFailure::Error)?;
    let facts = ctx
        .repos()
        .facts(key(repo), library_deadline(super::GIT_TIMEOUT))
        .await
        .map_err(|e| WriteFailure::Error(git_error(repo, "read a wiki", e)))?;
    let branch = facts
        .head_branch
        .clone()
        .ok_or(WriteFailure::Error(Error::Internal))?;
    let new_branch = (facts.empty || facts.head_unborn).then_some(NewBranch { start: None });
    let request = cove_git::write::CommitFiles {
        branch,
        new_branch,
        expected_tip: None,
        changes,
        message,
        author: identity.clone(),
        committer: identity,
        signoff: false,
        allow_empty: false,
    };
    match ctx
        .repos()
        .commit_files(key(repo), request, library_deadline(super::GIT_TIMEOUT))
        .await
    {
        Ok(done) => Ok(Some(done)),
        Err(WriteError::NothingToCommit) => Ok(None),
        Err(WriteError::Conflicts(conflicts)) => Err(WriteFailure::Conflicts(conflicts)),
        Err(WriteError::TipChanged { .. }) => Err(WriteFailure::Error(Error::conflict(codes::PAGE_CHANGED))),
        Err(WriteError::Git(e)) => Err(WriteFailure::Error(git_error(repo, "write a wiki", e))),
        Err(e) => {
            tracing::error!(repo = %repo, error = %e, "cannot write a wiki");
            Err(WriteFailure::Error(Error::Internal))
        }
    }
}

/// Why [`commit`] did not commit.
pub(crate) enum WriteFailure {
    /// A failure to return as it is.
    Error(Error),
    /// Paths that do not fit the tree.
    Conflicts(Vec<cove_git::write::PathConflict>),
}

impl WriteFailure {
    /// The error of a failure where a missing path is a missing page.
    pub(crate) fn into_error(self) -> Error {
        match self {
            WriteFailure::Error(e) => e,
            WriteFailure::Conflicts(conflicts) => {
                let kind = conflicts.into_iter().next().map(|c| c.kind);
                match kind {
                    Some(ConflictKind::AlreadyExists) => Error::conflict(codes::PAGE_EXISTS),
                    Some(ConflictKind::BlobChanged { .. }) => Error::conflict(codes::PAGE_CHANGED),
                    Some(ConflictKind::NotFound) => Error::NotFound,
                    Some(ConflictKind::ParentNotADirectory | ConflictKind::NotAFile) => {
                        Error::conflict(codes::PAGE_EXISTS)
                    }
                    Some(ConflictKind::InvalidPath | ConflictKind::Duplicate) | None => {
                        Error::invalid("name", base_codes::INVALID)
                    }
                }
            }
        }
    }
}

/// Records what happened in the event bus. Failures are logged: the git change is done.
pub(crate) async fn publish(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoId,
    kind: WikiChangeKind,
    page: Option<&str>,
    from: Option<&str>,
    commit: Option<&str>,
) {
    let result = async {
        let mut uow = ctx.write(actor).await?;
        uow.publish(Event::WikiChanged(WikiChange::new(
            repo, kind, page, from, commit,
        )));
        uow.commit().await?;
        Ok::<(), Error>(())
    }
    .await;
    if let Err(error) = result {
        tracing::error!(repo = %repo, %error, "cannot record a change of a wiki");
    }
}

/// Creates or changes a page.
///
/// Errors: `NotFound`, `Forbidden`, `Unauthenticated` (the access check; archived repositories are
/// `Conflict` `repository_archived`); `Invalid` on `name`, `content` (`too_large`), `message`
/// (`too_long`), `expected_sha`; `NotFound` for [`WriteMode::Update`] of a missing page; `Conflict`
/// [`codes::PAGE_EXISTS`], [`codes::PAGE_CHANGED`].
pub async fn write_page(ctx: &Ctx, actor: &Actor, input: WritePage) -> Result<WriteResult, Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let name = name_of(&input.name, "name")?;
    check_sha(&input.expected_sha)?;
    if input.content.len() > MAX_PAGE_BYTES {
        return Err(Error::invalid("content", base_codes::TOO_LARGE));
    }
    let existing = read_page(ctx, repo, &name, "HEAD").await?;
    let (expect, created) = match (input.mode, &existing) {
        (WriteMode::Create, Some(_)) => return Err(Error::conflict(codes::PAGE_EXISTS)),
        (WriteMode::Create, None) => (Expect::Absent, true),
        (WriteMode::Update, None) => return Err(Error::NotFound),
        (WriteMode::Update, Some(_)) => (expect_of(&input.expected_sha), false),
        (WriteMode::Upsert, None) => (Expect::Absent, true),
        (WriteMode::Upsert, Some(_)) => (expect_of(&input.expected_sha), false),
    };
    // A page that does not exist cannot be what the caller read.
    if created && input.expected_sha.is_some() && input.mode != WriteMode::Create {
        return Err(Error::conflict(codes::PAGE_CHANGED));
    }
    let title = names::display_name(&name);
    let message = message_or(
        input.message.as_deref(),
        if created {
            format!("Add page '{title}'")
        } else {
            format!("Edit page '{title}'")
        },
    )?;
    let done = commit(
        ctx,
        actor,
        repo,
        vec![FileChange::Write {
            path: names::file_path(&name),
            content: input.content.into_bytes(),
            mode: None,
            expect,
        }],
        message,
    )
    .await
    .map_err(WriteFailure::into_error)?;
    let commit_id = done.as_ref().map(|d| d.commit.to_hex());
    if let Some(id) = &commit_id {
        let kind = if created {
            WikiChangeKind::PageCreated
        } else {
            WikiChangeKind::PageUpdated
        };
        publish(ctx, actor, repo, kind, Some(&name), None, Some(id)).await;
    }
    let page = read_page(ctx, repo, &name, "HEAD")
        .await?
        .ok_or(Error::Internal)?;
    Ok(WriteResult {
        page,
        commit: commit_id,
    })
}

/// Renames a page (a move of its file, folders are made as needed).
///
/// Errors: as [`write_page`]; `NotFound` for a missing page; `Invalid` on `new_name`, also for the special
/// pages (they cannot be renamed or made by renaming); `Conflict` [`codes::PAGE_EXISTS`] when the new name
/// is taken.
pub async fn rename_page(ctx: &Ctx, actor: &Actor, input: RenamePage) -> Result<WriteResult, Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let from = name_of(&input.name, "name")?;
    let to = name_of(&input.new_name, "new_name")?;
    check_sha(&input.expected_sha)?;
    if names::is_special(&from) {
        return Err(Error::invalid("name", base_codes::INVALID));
    }
    if names::is_special(&to) {
        return Err(Error::invalid("new_name", base_codes::INVALID));
    }
    if from == to {
        return Err(Error::invalid("new_name", base_codes::INVALID));
    }
    if read_page(ctx, repo, &from, "HEAD").await?.is_none() {
        return Err(Error::NotFound);
    }
    let message = message_or(
        input.message.as_deref(),
        format!(
            "Rename page '{}' to '{}'",
            names::display_name(&from),
            names::display_name(&to)
        ),
    )?;
    let done = commit(
        ctx,
        actor,
        repo,
        vec![FileChange::Move {
            from: names::file_path(&from),
            to: names::file_path(&to),
            content: None,
            mode: None,
            expect: expect_of(&input.expected_sha),
        }],
        message,
    )
    .await
    .map_err(WriteFailure::into_error)?;
    let commit_id = done.as_ref().map(|d| d.commit.to_hex());
    publish(
        ctx,
        actor,
        repo,
        WikiChangeKind::PageRenamed,
        Some(&to),
        Some(&from),
        commit_id.as_deref(),
    )
    .await;
    let page = read_page(ctx, repo, &to, "HEAD").await?.ok_or(Error::Internal)?;
    Ok(WriteResult {
        page,
        commit: commit_id,
    })
}

/// Deletes a page. The result holds the page as it was.
///
/// Errors: as [`write_page`]; `NotFound` for a missing page.
pub async fn delete_page(ctx: &Ctx, actor: &Actor, input: DeletePage) -> Result<WriteResult, Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let name = name_of(&input.name, "name")?;
    check_sha(&input.expected_sha)?;
    let before = read_page(ctx, repo, &name, "HEAD")
        .await?
        .ok_or(Error::NotFound)?;
    let message = message_or(
        input.message.as_deref(),
        format!("Delete page '{}'", names::display_name(&name)),
    )?;
    let done = commit(
        ctx,
        actor,
        repo,
        vec![FileChange::Delete {
            path: names::file_path(&name),
            expect: expect_of(&input.expected_sha),
        }],
        message,
    )
    .await
    .map_err(WriteFailure::into_error)?;
    let commit_id = done.as_ref().map(|d| d.commit.to_hex());
    publish(
        ctx,
        actor,
        repo,
        WikiChangeKind::PageDeleted,
        Some(&name),
        None,
        commit_id.as_deref(),
    )
    .await;
    Ok(WriteResult {
        page: before,
        commit: commit_id,
    })
}

/// Whether `data` looks like what the ending of `path` says (so an image upload is an image).
fn matches_ending(path: &str, data: &[u8]) -> bool {
    let ending = path
        .rsplit_once('.')
        .map_or(String::new(), |(_, e)| e.to_ascii_lowercase());
    match ending.as_str() {
        "png" => data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
        "jpg" | "jpeg" => data.starts_with(&[0xFF, 0xD8, 0xFF]),
        "gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        "webp" => data.len() > 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP",
        "pdf" => data.starts_with(b"%PDF-"),
        _ => false,
    }
}

/// Adds a file (an image or a PDF) to the wiki, for pages to show. Returns the path.
///
/// Errors: as [`write_page`]; `Invalid` on `path` (a name or an ending the wiki does not take) and
/// `data` (`empty`: `required`, `too_large`, `invalid_image`: not what the ending says); `Conflict`
/// [`codes::PAGE_EXISTS`] when the path is taken.
pub async fn upload_asset(ctx: &Ctx, actor: &Actor, input: UploadAsset) -> Result<String, Error> {
    let granted = authorize_write(ctx, actor, &input.repo).await?;
    let repo = granted.row().id;
    let path = names::check_asset_path(&input.path).map_err(|code| Error::invalid("path", code))?;
    if asset_type(&path).is_none() || path.ends_with(".txt") {
        return Err(Error::invalid("path", base_codes::INVALID));
    }
    if input.data.is_empty() {
        return Err(Error::invalid("data", base_codes::REQUIRED));
    }
    if input.data.len() > MAX_ASSET_BYTES {
        return Err(Error::invalid("data", base_codes::TOO_LARGE));
    }
    if !matches_ending(&path, &input.data) {
        return Err(Error::invalid("data", base_codes::INVALID_IMAGE));
    }
    let message = message_or(input.message.as_deref(), format!("Add file '{path}'"))?;
    let done = commit(
        ctx,
        actor,
        repo,
        vec![FileChange::Write {
            path: path.clone(),
            content: input.data,
            mode: None,
            expect: Expect::Absent,
        }],
        message,
    )
    .await
    .map_err(WriteFailure::into_error)?;
    publish(
        ctx,
        actor,
        repo,
        WikiChangeKind::FileAdded,
        Some(&path),
        None,
        done.as_ref().map(|d| d.commit.to_hex()).as_deref(),
    )
    .await;
    Ok(path)
}
