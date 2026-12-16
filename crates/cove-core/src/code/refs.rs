//! Revisions, branches and tags (E07.1).

use cove_git::code as git;
use serde::Serialize;

use super::{GIT_TIMEOUT, authorize, git_error, page_of, revision_of};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::deadline::library_deadline;
use crate::error::Error;
use crate::page::{Page, PageRequest};
use crate::repos::RepoRef;

/// What a revision name was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionKind {
    /// `HEAD`.
    Head,
    /// A branch.
    Branch,
    /// A tag.
    Tag,
    /// A commit id.
    Commit,
    /// Another reference given by its full name.
    Reference,
}

/// A revision resolved to a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct ResolvedRevision {
    /// The name as asked for (`HEAD` when none was).
    pub name: String,
    /// What it was.
    pub kind: RevisionKind,
    /// The full reference name (`refs/heads/main`), for `HEAD` the branch it points at.
    pub ref_name: Option<String>,
    /// The commit id (hex).
    pub commit: String,
    /// The id of the commit's root tree (hex).
    pub tree: String,
}

impl From<git::Revision> for ResolvedRevision {
    fn from(rev: git::Revision) -> Self {
        Self {
            name: rev.spec,
            kind: match rev.kind {
                git::RevisionKind::Head => RevisionKind::Head,
                git::RevisionKind::Branch => RevisionKind::Branch,
                git::RevisionKind::Tag => RevisionKind::Tag,
                git::RevisionKind::Commit => RevisionKind::Commit,
                git::RevisionKind::Reference => RevisionKind::Reference,
            },
            ref_name: rev.ref_name,
            commit: rev.commit.to_hex(),
            tree: rev.tree.to_hex(),
        }
    }
}

/// Resolves a revision name to a commit (see the module docs for what a name may be). Absent: `HEAD`.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `revision` (`unknown`, `ambiguous`,
/// `too_long`, `invalid`); `DeadlineExceeded`.
pub async fn resolve_revision(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    rev: Option<&str>,
) -> Result<ResolvedRevision, Error> {
    let granted = authorize(ctx, actor, &repo).await?;
    let id = granted.row().id;
    let rev = revision_of(rev)?;
    ctx.repos()
        .resolve_revision(id.get(), &rev, library_deadline(GIT_TIMEOUT))
        .await
        .map(ResolvedRevision::from)
        .map_err(|e| git_error(id, "resolve a revision", e))
}

/// How far a branch or tag is from the default branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Divergence {
    /// Commits the reference has that the default branch has not.
    pub ahead: u64,
    /// Commits the default branch has that the reference has not.
    pub behind: u64,
}

impl From<git::Divergence> for Divergence {
    fn from(d: git::Divergence) -> Self {
        Self {
            ahead: d.ahead,
            behind: d.behind,
        }
    }
}

/// A branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Branch {
    /// The short name (`feature/x`).
    pub name: String,
    /// The tip commit (hex).
    pub commit: String,
    /// The committer time of the tip, Unix seconds.
    pub commit_time: Option<i64>,
    /// The first line of the tip's message.
    pub summary: String,
    /// The tip's author.
    pub author: String,
    /// The default branch of the repository.
    pub is_default: bool,
    /// The distance from the default branch, when asked for.
    pub divergence: Option<Divergence>,
    /// The combined commit status of the tip, when anything was reported for it (E12.3).
    pub status: Option<crate::statuses::CommitStatusSummary>,
}

/// What an annotated tag says: its message and who tagged when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct TagAnnotation {
    /// The message, without a trailing signature block, cut at 2 KiB.
    pub message: String,
    /// The message was cut.
    pub truncated: bool,
    /// The tagger's name.
    pub tagger: Option<String>,
    /// When the tag was made, Unix seconds.
    pub tagger_time: Option<i64>,
}

/// A tag.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Tag {
    /// The short name (`v1.0`).
    pub name: String,
    /// The commit the tag leads to (hex; an annotated tag is peeled).
    pub commit: String,
    /// An annotated tag: the id of the tag object (hex).
    pub tag_object: Option<String>,
    /// An annotated tag: its message and tagger.
    pub annotation: Option<TagAnnotation>,
    /// The committer time of the commit, Unix seconds.
    pub commit_time: Option<i64>,
    /// The first line of the commit's message.
    pub summary: String,
    /// The commit's author.
    pub author: String,
    /// The distance from the default branch, when asked for.
    pub divergence: Option<Divergence>,
}

/// Input of [`list_branches`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListBranches {
    /// The repository.
    pub repo: RepoRef,
    /// Only names that contain this text.
    pub query: Option<String>,
    /// Add ahead/behind against the default branch (one shared walk per page).
    pub divergence: bool,
    /// The page.
    pub page: PageRequest,
}

/// Input of [`list_tags`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListTags {
    /// The repository.
    pub repo: RepoRef,
    /// Only names that contain this text.
    pub query: Option<String>,
    /// Add ahead/behind against the default branch.
    pub divergence: bool,
    /// The page.
    pub page: PageRequest,
}

async fn list(
    ctx: &Ctx,
    actor: &Actor,
    repo: &RepoRef,
    kind: git::RefKind,
    query: Option<String>,
    divergence: bool,
    page: &PageRequest,
) -> Result<(git::ReferenceList, crate::RepoId), Error> {
    let granted = authorize(ctx, actor, repo).await?;
    let id = granted.row().id;
    let query = query.filter(|q| !q.is_empty());
    if query.as_ref().is_some_and(|q| q.len() > 256) {
        return Err(Error::invalid("query", crate::codes::TOO_LONG));
    }
    let after = match &page.cursor {
        Some(cursor) => Some(cursor.decode::<String>(match kind {
            git::RefKind::Branch => "branches",
            git::RefKind::Tag => "tags",
        })?),
        None => None,
    };
    let mut request = git::ListReferences::new(kind, page.limit() as usize);
    request.after = after;
    request.contains = query;
    request.divergence = divergence;
    request.base = Some(granted.row().default_branch.clone());
    let found = ctx
        .repos()
        .list_references(id.get(), request, library_deadline(GIT_TIMEOUT))
        .await
        .map_err(|e| git_error(id, "list references", e))?;
    Ok((found, id))
}

/// Lists the branches in byte order of their names, with the tip commit and on request ahead/behind
/// against the default branch. The cursor is the last name.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`, `query`; `DeadlineExceeded`.
pub async fn list_branches(ctx: &Ctx, actor: &Actor, input: ListBranches) -> Result<Page<Branch>, Error> {
    let (found, repo_id) = list(
        ctx,
        actor,
        &input.repo,
        git::RefKind::Branch,
        input.query,
        input.divergence,
        &input.page,
    )
    .await?;
    let shas: Vec<String> = found.items.iter().map(|b| b.commit.to_hex()).collect();
    let mut summaries = crate::statuses::summaries_of_commits(ctx, repo_id, &shas)
        .await?
        .into_iter();
    let items = found
        .items
        .into_iter()
        .map(|b| Branch {
            name: b.name,
            commit: b.commit.to_hex(),
            commit_time: b.commit_time,
            summary: b.summary,
            author: b.author,
            is_default: b.is_default,
            divergence: b.divergence.map(Divergence::from),
            status: summaries.next().flatten(),
        })
        .collect();
    Ok(page_of("branches", items, found.has_more, |b: &Branch| {
        b.name.clone()
    }))
}

/// Lists the tags in byte order of their names, with the commit each leads to. The cursor is the last
/// name. Tags that lead to a tree or a blob are left out.
///
/// Errors: as [`list_branches`].
pub async fn list_tags(ctx: &Ctx, actor: &Actor, input: ListTags) -> Result<Page<Tag>, Error> {
    let (found, _) = list(
        ctx,
        actor,
        &input.repo,
        git::RefKind::Tag,
        input.query,
        input.divergence,
        &input.page,
    )
    .await?;
    let items = found
        .items
        .into_iter()
        .map(|t| Tag {
            name: t.name,
            commit: t.commit.to_hex(),
            tag_object: t.tag_object.map(|id| id.to_hex()),
            annotation: t.annotation.map(|a| TagAnnotation {
                message: a.message,
                truncated: a.truncated,
                tagger: a.tagger,
                tagger_time: a.tagger_time,
            }),
            commit_time: t.commit_time,
            summary: t.summary,
            author: t.author,
            divergence: t.divergence.map(Divergence::from),
        })
        .collect();
    Ok(page_of("tags", items, found.has_more, |t: &Tag| t.name.clone()))
}
