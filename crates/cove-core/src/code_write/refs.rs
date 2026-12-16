//! The branch and tag service (E07.9): create, rename and delete branches; create (lightweight and
//! annotated) and delete tags.

use cove_git::receive::RefUpdate;
use cove_git::write::{self as git, Annotation, WriteError};
use serde::Serialize;

use super::{
    GIT_TIMEOUT, RefChange, authorize_write, codes as write_codes, commit_identity, protect, record_push,
    write_error,
};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::{Error, FieldError, Validation, codes};
use crate::events::{Event, RepositoryUpdated};
use crate::repos::{RepoAccess, RepoRef, Repository};

/// The longest tag message, in bytes.
const MAX_TAG_MESSAGE: usize = 64 * 1024;

/// A branch or a tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    /// A branch (`refs/heads/`).
    Branch,
    /// A tag (`refs/tags/`).
    Tag,
}

/// What happened to the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefAction {
    /// It was created.
    Created,
    /// A branch got a new name.
    Renamed,
    /// It was deleted.
    Deleted,
}

/// The result of a reference service: names the reference and what it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RefResult {
    /// Branch or tag.
    pub kind: RefKind,
    /// What happened.
    pub action: RefAction,
    /// The short name (the new one after a rename).
    pub name: String,
    /// The full name (`refs/heads/main`).
    pub reference: String,
    /// After a rename: the old full name.
    pub previous_reference: Option<String>,
    /// What the reference held before (hexadecimal; absent when created).
    pub old: Option<String>,
    /// What it holds now (absent when deleted): the tip of a branch, the tag object of an annotated tag or
    /// the commit of a lightweight one.
    pub new: Option<String>,
    /// The commit it leads to (an annotated tag is peeled).
    pub commit: Option<String>,
    /// A tag with a tag object of its own.
    pub annotated: bool,
}

/// Creates a branch.
#[derive(Clone, Debug)]
pub struct CreateBranch {
    /// The repository.
    pub repo: RepoRef,
    /// The new branch's short name.
    pub name: String,
    /// The revision it starts at (branch, tag, commit id); default: the default branch.
    pub start: Option<String>,
}

/// Renames a branch.
#[derive(Clone, Debug)]
pub struct RenameBranch {
    /// The repository.
    pub repo: RepoRef,
    /// The branch's short name.
    pub name: String,
    /// The new short name.
    pub new_name: String,
    /// The tip the caller read; a branch elsewhere is `Conflict reference_changed`.
    pub expected_tip: Option<String>,
}

/// Deletes a branch.
#[derive(Clone, Debug)]
pub struct DeleteBranch {
    /// The repository.
    pub repo: RepoRef,
    /// The branch's short name.
    pub name: String,
    /// The tip the caller read; a branch elsewhere is `Conflict reference_changed`.
    pub expected_tip: Option<String>,
}

/// Creates a tag.
#[derive(Clone, Debug)]
pub struct CreateTag {
    /// The repository.
    pub repo: RepoRef,
    /// The tag's short name.
    pub name: String,
    /// The revision it points at (branch, tag, commit id); default: the default branch.
    pub target: Option<String>,
    /// A message makes the tag annotated (tagger: the actor); without one it is lightweight.
    pub message: Option<String>,
}

/// Deletes a tag.
#[derive(Clone, Debug)]
pub struct DeleteTag {
    /// The repository.
    pub repo: RepoRef,
    /// The tag's short name.
    pub name: String,
    /// What the tag held when the caller read it (the commit of a lightweight tag, the tag object of an
    /// annotated one).
    pub expected: Option<String>,
}

fn check_name(v: &mut Validation, field: &'static str, name: &str) {
    v.check(field, crate::repos::rules::check_branch(name));
}

fn check_revision(v: &mut Validation, field: &'static str, rev: Option<&str>) {
    if let Some(rev) = rev
        && (rev.trim().is_empty() || rev.len() > 1024 || rev.contains('\0'))
    {
        v.check(field, Err(codes::INVALID));
    }
}

fn check_id(v: &mut Validation, field: &'static str, id: Option<&str>) {
    if let Some(id) = id
        && !super::commit::is_object_id(id)
    {
        v.check(field, Err(codes::INVALID));
    }
}

/// The error of a reference operation: names of what is missing are `name`, a moved reference is
/// `reference_changed`.
fn ref_error(repo: crate::RepoId, what: &'static str, error: WriteError) -> Error {
    match error {
        WriteError::TipChanged { .. } => Error::conflict(write_codes::REFERENCE_CHANGED),
        WriteError::BranchNotFound => Error::invalid("name", codes::UNKNOWN),
        WriteError::InvalidName => Error::invalid("name", codes::INVALID),
        WriteError::StartNotFound => Error::invalid("start", codes::UNKNOWN),
        WriteError::InvalidInput => Error::invalid("message", codes::INVALID),
        other => write_error(repo, what, other),
    }
}

fn update(reference: &str, old: Option<cove_git::ObjectId>, new: Option<cove_git::ObjectId>) -> RefUpdate {
    RefUpdate {
        name: reference.to_owned(),
        old,
        new,
    }
}

/// Creates a branch at a revision.
///
/// Errors: the access check as for [`commit_files`](super::commit_files); `Invalid` on `name`
/// (`required`, `too_long`, `invalid`), `start` (`invalid`, `unknown`); `Conflict`
/// [`BRANCH_EXISTS`](write_codes::BRANCH_EXISTS), [`NAME_CONFLICT`](write_codes::NAME_CONFLICT); whatever
/// the protection hook returns. Publishes [`Event::RepositoryPushed`].
pub async fn create_branch(ctx: &Ctx, actor: &Actor, input: CreateBranch) -> Result<RefResult, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let mut v = Validation::new();
    check_name(&mut v, "name", &input.name);
    check_revision(&mut v, "start", input.start.as_deref());
    v.finish()?;
    let reference = format!("refs/heads/{}", input.name);
    protect(
        ctx,
        actor,
        repository.id,
        &reference,
        RefChange::Create,
        None,
        &[],
    )
    .await?;
    let start = input
        .start
        .clone()
        .unwrap_or_else(|| repository.default_branch.clone());
    let done = ctx
        .repos()
        .create_branch(
            repository.id.get(),
            git::CreateBranch {
                name: input.name.clone(),
                start,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| ref_error(repository.id, "create_branch", e))?;
    record_push(
        ctx,
        actor,
        repository.id,
        vec![update(&reference, None, done.new)],
    )
    .await;
    Ok(result(
        RefKind::Branch,
        RefAction::Created,
        &input.name,
        done,
        None,
        false,
    ))
}

/// Renames a branch. Renaming the default branch needs admin access (it changes a setting) and moves the
/// default branch with it.
///
/// Errors: as [`create_branch`]; `Invalid` on `name` (`unknown`: no such branch) and `new_name`;
/// `Conflict` `branch_exists` (the new name is taken), `reference_changed`.
pub async fn rename_branch(ctx: &Ctx, actor: &Actor, input: RenameBranch) -> Result<RefResult, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let mut v = Validation::new();
    check_name(&mut v, "name", &input.name);
    check_name(&mut v, "new_name", &input.new_name);
    check_id(&mut v, "expected_tip", input.expected_tip.as_deref());
    v.finish()?;
    let is_default = input.name == repository.default_branch;
    if is_default && repository.permission < RepoAccess::Admin {
        return Err(Error::Forbidden);
    }
    let old_ref = format!("refs/heads/{}", input.name);
    let new_ref = format!("refs/heads/{}", input.new_name);
    protect(
        ctx,
        actor,
        repository.id,
        &old_ref,
        RefChange::Rename,
        Some(&new_ref),
        &[],
    )
    .await?;
    let done = ctx
        .repos()
        .rename_branch(
            repository.id.get(),
            git::RenameBranch {
                from: input.name.clone(),
                to: input.new_name.clone(),
                expected: input.expected_tip.clone(),
                move_head: is_default,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| ref_error(repository.id, "rename_branch", e))?;
    if is_default {
        follow_default_branch(ctx, actor, &repository, &input.new_name).await;
    }
    record_push(
        ctx,
        actor,
        repository.id,
        vec![update(&old_ref, done.old, None), update(&new_ref, None, done.new)],
    )
    .await;
    Ok(result(
        RefKind::Branch,
        RefAction::Renamed,
        &input.new_name,
        done,
        Some(old_ref),
        false,
    ))
}

/// Stores the new name of the default branch after it was renamed (`HEAD` moved already).
async fn follow_default_branch(ctx: &Ctx, actor: &Actor, repository: &Repository, new_name: &str) {
    let outcome: Result<(), Error> = async {
        let mut uow = ctx.write(actor).await?;
        let now = uow.now();
        let lower_name = crate::repos::rules::lower_name(&repository.name);
        cove_store::repos::update(
            uow.tx(),
            repository.id,
            &cove_store::repos::RepoUpdate {
                name: &repository.name,
                lower_name: &lower_name,
                description: &repository.description,
                website: &repository.website,
                default_branch: new_name,
                now,
            },
        )
        .await?;
        uow.publish(Event::RepositoryUpdated(RepositoryUpdated::new(
            repository.id,
            repository.owner.id,
            &repository.name,
            None,
            vec!["default_branch"],
        )));
        uow.commit().await?;
        Ok(())
    }
    .await;
    if let Err(error) = outcome {
        tracing::error!(repo = %repository.id, %error, "cannot store the renamed default branch");
    }
}

/// Deletes a branch. The default branch cannot be deleted.
///
/// Errors: as [`create_branch`]; `Invalid` on `name` (`unknown`); `Conflict`
/// [`DEFAULT_BRANCH`](write_codes::DEFAULT_BRANCH), `reference_changed`.
pub async fn delete_branch(ctx: &Ctx, actor: &Actor, input: DeleteBranch) -> Result<RefResult, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let mut v = Validation::new();
    check_name(&mut v, "name", &input.name);
    check_id(&mut v, "expected_tip", input.expected_tip.as_deref());
    v.finish()?;
    if input.name == repository.default_branch {
        return Err(Error::conflict(write_codes::DEFAULT_BRANCH));
    }
    let reference = format!("refs/heads/{}", input.name);
    protect(
        ctx,
        actor,
        repository.id,
        &reference,
        RefChange::Delete,
        None,
        &[],
    )
    .await?;
    let done = ctx
        .repos()
        .delete_branch(
            repository.id.get(),
            git::DeleteRef {
                name: input.name.clone(),
                expected: input.expected_tip.clone(),
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| ref_error(repository.id, "delete_branch", e))?;
    record_push(
        ctx,
        actor,
        repository.id,
        vec![update(&reference, done.old, None)],
    )
    .await;
    Ok(result(
        RefKind::Branch,
        RefAction::Deleted,
        &input.name,
        done,
        None,
        false,
    ))
}

/// Creates a lightweight tag, or an annotated one when a message is given.
///
/// Errors: as [`create_branch`]; `Invalid` on `name`, `target` (`unknown`), `message` (`too_long`,
/// `required` when only blanks); `Conflict` [`TAG_EXISTS`](write_codes::TAG_EXISTS),
/// [`NAME_CONFLICT`](write_codes::NAME_CONFLICT).
pub async fn create_tag(ctx: &Ctx, actor: &Actor, input: CreateTag) -> Result<RefResult, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let mut fields: Vec<FieldError> = Vec::new();
    let mut v = Validation::new();
    check_name(&mut v, "name", &input.name);
    check_revision(&mut v, "target", input.target.as_deref());
    if let Some(message) = &input.message {
        if message.trim().is_empty() {
            v.check("message", Err(codes::REQUIRED));
        } else if message.len() > MAX_TAG_MESSAGE {
            v.check("message", Err(codes::TOO_LONG));
        }
    }
    if let Err(Error::Invalid { fields: found }) = v.finish() {
        fields = found;
    }
    if !fields.is_empty() {
        return Err(Error::Invalid { fields });
    }
    let reference = format!("refs/tags/{}", input.name);
    protect(
        ctx,
        actor,
        repository.id,
        &reference,
        RefChange::Create,
        None,
        &[],
    )
    .await?;
    let annotation = match &input.message {
        Some(message) => Some(Annotation {
            message: message.clone(),
            tagger: commit_identity(ctx, actor).await?,
        }),
        None => None,
    };
    let done = ctx
        .repos()
        .create_tag(
            repository.id.get(),
            git::CreateTag {
                name: input.name.clone(),
                target: input
                    .target
                    .clone()
                    .unwrap_or_else(|| repository.default_branch.clone()),
                annotation,
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| match e {
            WriteError::StartNotFound => Error::invalid("target", codes::UNKNOWN),
            e => ref_error(repository.id, "create_tag", e),
        })?;
    record_push(
        ctx,
        actor,
        repository.id,
        vec![update(&reference, None, done.new)],
    )
    .await;
    let annotated = input.message.is_some();
    Ok(result(
        RefKind::Tag,
        RefAction::Created,
        &input.name,
        done,
        None,
        annotated,
    ))
}

/// Deletes a tag.
///
/// Errors: as [`create_branch`]; `Invalid` on `name` (`unknown`); `Conflict` `reference_changed`.
pub async fn delete_tag(ctx: &Ctx, actor: &Actor, input: DeleteTag) -> Result<RefResult, Error> {
    let (repository, _) = authorize_write(ctx, actor, input.repo.clone()).await?;
    let mut v = Validation::new();
    check_name(&mut v, "name", &input.name);
    check_id(&mut v, "expected", input.expected.as_deref());
    v.finish()?;
    let reference = format!("refs/tags/{}", input.name);
    protect(
        ctx,
        actor,
        repository.id,
        &reference,
        RefChange::Delete,
        None,
        &[],
    )
    .await?;
    let done = ctx
        .repos()
        .delete_tag(
            repository.id.get(),
            git::DeleteRef {
                name: input.name.clone(),
                expected: input.expected.clone(),
            },
            library_deadline(GIT_TIMEOUT),
        )
        .await
        .map_err(|e| ref_error(repository.id, "delete_tag", e))?;
    let annotated = done.old != done.commit;
    record_push(
        ctx,
        actor,
        repository.id,
        vec![update(&reference, done.old, None)],
    )
    .await;
    Ok(result(
        RefKind::Tag,
        RefAction::Deleted,
        &input.name,
        done,
        None,
        annotated,
    ))
}

fn result(
    kind: RefKind,
    action: RefAction,
    name: &str,
    done: git::RefChanged,
    previous: Option<String>,
    annotated: bool,
) -> RefResult {
    let annotated = match kind {
        RefKind::Branch => false,
        RefKind::Tag => annotated,
    };
    RefResult {
        kind,
        action,
        name: name.to_owned(),
        reference: done.reference,
        previous_reference: previous,
        old: done.old.map(|id| id.to_hex()),
        new: done.new.map(|id| id.to_hex()),
        commit: done.commit.map(|id| id.to_hex()),
        annotated,
    }
}
