//! Artifacts of runs for people (E22.8): listing, downloading and deleting what jobs uploaded. The
//! upload and download protocol of the jobs themselves is [`super::results`].
//!
//! | Function | Who may |
//! |---|---|
//! | [`list_run_artifacts`], [`list_artifacts`], [`get_artifact`], [`download_artifact`] | whoever may read the code of the repository |
//! | [`delete_artifact`] | whoever may write the code of the repository |
//!
//! An artifact is kept until its expiry (the instance's retention, or less when the job asked for it); the
//! scheduled job [`super::cleanup::CLEANUP_JOB`] removes expired artifacts and uploads nobody finished.

use cove_store::Timestamp;
use cove_store::actions::artifacts::{self as store, ArtifactRow};
use cove_store::ids::{ActionRunId, RepoId};
use serde::Serialize;

use super::results::{ArtifactContent, remove_rows};
use super::runs::{authorize_write, load_run};
use crate::actor::Actor;
use crate::attachments;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::RepoRef;

const ARTIFACTS_LIST: &str = "action_artifacts";

/// An artifact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Artifact {
    /// The id.
    pub id: i64,
    /// The repository.
    pub repository: RepoId,
    /// The run it belongs to.
    pub run: ActionRunId,
    /// The number of that run in its repository.
    pub run_number: i64,
    /// The name.
    pub name: String,
    /// The size in bytes.
    pub size: i64,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it is removed.
    pub expires_at: Timestamp,
}

impl Artifact {
    fn from_row(row: ArtifactRow, run_number: i64) -> Self {
        Self {
            id: row.id,
            repository: row.repository_id,
            run: row.run_id,
            run_number,
            name: row.name,
            size: row.size,
            created_at: row.created_at,
            expires_at: row.expires_at,
        }
    }
}

async fn run_numbers(ctx: &Ctx, rows: &[ArtifactRow]) -> Result<Vec<i64>, Error> {
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let run = cove_store::actions::runs::get_run(ctx.store().reader(), row.run_id)
            .await?
            .ok_or(Error::Internal)?;
        out.push(run.run_number);
    }
    Ok(out)
}

/// The finished artifacts of a run, by name.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound` (also for a run of another repository).
pub async fn list_run_artifacts(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    run_number: i64,
) -> Result<Vec<Artifact>, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let run = load_run(ctx, granted.row().id, run_number).await?;
    let rows = store::list_for_run(ctx.store().reader(), run.id, true, 1000).await?;
    Ok(rows
        .into_iter()
        .map(|row| Artifact::from_row(row, run_number))
        .collect())
}

/// The finished artifacts of a repository, newest first, optionally of one name.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Invalid` on `cursor`.
pub async fn list_artifacts(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    name: Option<&str>,
    page: PageRequest,
) -> Result<Page<Artifact>, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let before: Option<i64> = page
        .cursor
        .as_ref()
        .map(|c| c.decode(ARTIFACTS_LIST))
        .transpose()?;
    let limit = page.limit();
    let rows =
        store::list_for_repository(ctx.store().reader(), granted.row().id, name, before, limit + 1).await?;
    let numbers = run_numbers(ctx, &rows).await?;
    let paired: Vec<(ArtifactRow, i64)> = rows.into_iter().zip(numbers).collect();
    Ok(Page::from_probe(
        paired,
        limit,
        |last| Cursor::encode(ARTIFACTS_LIST, &last.0.id),
        |(row, number)| Artifact::from_row(row, number),
    ))
}

async fn load(ctx: &Ctx, repository: RepoId, id: i64) -> Result<(ArtifactRow, i64), Error> {
    let row = store::get(ctx.store().reader(), id)
        .await?
        .filter(|r| r.repository_id == repository && r.status == "available")
        .ok_or(Error::NotFound)?;
    let numbers = run_numbers(ctx, std::slice::from_ref(&row)).await?;
    Ok((row, numbers[0]))
}

/// One artifact of the repository.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn get_artifact(ctx: &Ctx, actor: &Actor, repo: RepoRef, id: i64) -> Result<Artifact, Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let (row, number) = load(ctx, granted.row().id, id).await?;
    Ok(Artifact::from_row(row, number))
}

/// An artifact's content (a zip file), to stream.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`.
pub async fn download_artifact(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    id: i64,
) -> Result<(Artifact, ArtifactContent), Error> {
    let granted = crate::code::authorize(ctx, actor, &repo).await?;
    let (row, number) = load(ctx, granted.row().id, id).await?;
    let key = row.blob_sha256.clone().ok_or(Error::Internal)?;
    let reader = attachments::blob_open(ctx, &key).await?;
    let content = ArtifactContent::new(row.size.max(0) as u64, reader);
    Ok((Artifact::from_row(row, number), content))
}

/// Deletes an artifact.
///
/// Errors: `Unauthenticated`, `Forbidden`, `NotFound`; `Conflict` for an archived repository.
pub async fn delete_artifact(ctx: &Ctx, actor: &Actor, repo: RepoRef, id: i64) -> Result<(), Error> {
    let repository = authorize_write(ctx, actor, &repo).await?;
    load(ctx, repository, id).await?;
    remove_rows(ctx, id).await
}
