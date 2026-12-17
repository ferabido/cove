//! Issue services behind the remaining Gitea surface (E09.16): comments across a repository, a comment by
//! id, deleting an issue, the followers of an issue and the tracked time of a repository.
//!
//! | Function | What | Who may |
//! |---|---|---|
//! | [`list_repository_comments`], [`get_repository_comment`] | comments of a repository's issues (and pull requests when their unit is readable) | whoever may read the issues unit |
//! | [`delete_issue`] | removes an issue or pull request with everything that hangs on it | administrators of the repository |
//! | [`list_issue_subscribers`] | users who follow an issue | whoever may read the issue |
//! | [`list_repository_time`] | tracked time across a repository | administrators: everyone's; others: their own |

use cove_store::Timestamp;
use cove_store::ids::{CommentId, TimeEntryId, UserId};
use cove_store::issue_deps as deps;
use cove_store::repo_surface as store;
use cove_store::users as user_store;

use super::time_tracking::TimeEntry;
use super::{Comment, IssueKind, IssueRef, IssueUser, load_issue, policy, read_issue};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::{Error, codes};
use crate::page::{Cursor, Page, PageRequest};
use crate::repos::access::{self, Db, RepoAccess, Wanted};
use crate::repos::{RepoRef, Unit};
use crate::users::UserRef;

const COMMENTS_LIST: &str = "repository_comments";
const SUBSCRIBERS_LIST: &str = "issue_subscribers";
const TIMES_LIST: &str = "repository_time";

/// A comment with the number of its issue.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepositoryComment {
    /// The number of the issue or pull request in the repository.
    pub number: i64,
    /// The comment belongs to a pull request.
    pub pull_request: bool,
    /// The comment.
    pub comment: Comment,
}

fn comment_of(row: store::RepoCommentRow) -> RepositoryComment {
    RepositoryComment {
        number: row.number,
        pull_request: row.issue_kind == IssueKind::PullRequest.as_db(),
        comment: Comment {
            id: row.id,
            issue: row.issue_id,
            author: IssueUser::of(row.actor_id, row.actor_name, row.actor_display_name),
            body: row.body,
            created_at: row.created_at,
            updated_at: row.updated_at,
            edited_at: row.edited_at,
        },
    }
}

/// The repository checked for reading the issues unit; whether the pull requests unit can be read too.
async fn readable(ctx: &Ctx, actor: &Actor, repo: &RepoRef) -> Result<(access::Authorized, bool), Error> {
    let mut resolver = access::Resolver::new(ctx, actor);
    let row = resolver.load(Db::Reader(ctx.store()), repo).await?;
    let granted = resolver
        .authorize(Db::Reader(ctx.store()), row, Wanted::read(Unit::Issues))
        .await?;
    let pulls = granted.row().pull_requests_enabled && granted.level().allows(Unit::PullRequests).is_some();
    Ok((granted, pulls))
}

/// The comments of a repository, oldest first, one page at a time; `since` and `before` narrow them by
/// time of the last change.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_repository_comments(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    since: Option<Timestamp>,
    before: Option<Timestamp>,
    page: PageRequest,
) -> Result<Page<RepositoryComment>, Error> {
    let after: Option<CommentId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(COMMENTS_LIST))
        .transpose()?;
    let (granted, pulls) = readable(ctx, actor, &repo).await?;
    let limit = page.limit();
    let rows = store::list_repository_comments(
        ctx.store().reader(),
        &store::ListRepoComments {
            repository_id: granted.row().id,
            issues: granted.row().issues_enabled,
            pulls,
            since,
            before,
            after,
            limit: limit + 1,
        },
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(COMMENTS_LIST, &row.id),
        comment_of,
    ))
}

/// One comment of a repository by id.
///
/// Errors: `NotFound` (also a comment of a unit that cannot be read), `Unauthenticated`, `Forbidden`.
pub async fn get_repository_comment(
    ctx: &Ctx,
    actor: &Actor,
    repo: RepoRef,
    id: CommentId,
) -> Result<RepositoryComment, Error> {
    let (granted, pulls) = readable(ctx, actor, &repo).await?;
    let row = store::get_repository_comment(ctx.store().reader(), granted.row().id, id)
        .await?
        .ok_or(Error::NotFound)?;
    let comment = comment_of(row);
    let allowed = if comment.pull_request {
        pulls
    } else {
        granted.row().issues_enabled
    };
    if allowed {
        Ok(comment)
    } else {
        Err(Error::NotFound)
    }
}

/// Deletes an issue or a pull request with its timeline, labels, assignees, reviews, subscriptions and
/// the rest. Administrators of the repository (Gitea: `DeleteIssue`).
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::REPOSITORY_ARCHIVED`].
/// Publishes no event (there is no issue left to notify about).
pub async fn delete_issue(ctx: &Ctx, actor: &Actor, issue: IssueRef) -> Result<(), Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (granted, row, kind) = load_issue(&mut uow, &mut resolver, &issue).await?;
    policy::delete_issue(actor, &granted, kind.unit())?;
    cove_store::repo_surface::delete_issue(uow.tx(), row.id).await?;
    uow.commit().await?;
    Ok(())
}

/// The users who follow an issue, in id order, one page at a time. Whoever may read the issue.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Invalid` on `cursor`.
pub async fn list_issue_subscribers(
    ctx: &Ctx,
    actor: &Actor,
    issue: IssueRef,
    page: PageRequest,
) -> Result<Page<IssueUser>, Error> {
    let after: Option<UserId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(SUBSCRIBERS_LIST))
        .transpose()?;
    let mut resolver = access::Resolver::new(ctx, actor);
    let (_granted, row, _kind) = read_issue(ctx, &mut resolver, &issue).await?;
    let limit = page.limit();
    let rows = store::issue_subscribers(ctx.store().reader(), row.id, after, limit + 1).await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(SUBSCRIBERS_LIST, &row.id),
        |row| IssueUser {
            id: row.id,
            name: row.name,
            display_name: row.display_name,
        },
    ))
}

/// Tracked time of an issue as listed across a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepositoryTime {
    /// The number of the issue.
    pub number: i64,
    /// The entry.
    pub entry: TimeEntry,
}

/// Input of [`list_repository_time`].
#[derive(Clone, Debug)]
pub struct ListRepositoryTime {
    /// The repository.
    pub repo: RepoRef,
    /// Only this user's time.
    pub user: Option<UserRef>,
    /// Refuse (`Forbidden`) instead of narrowing to the actor's own time when the actor may not see the
    /// time of `user`.
    pub strict: bool,
    /// Only entries at or after this time.
    pub since: Option<Timestamp>,
    /// Only entries at or before this time.
    pub before: Option<Timestamp>,
}

/// The tracked time of a repository's issues, newest first. Administrators of the repository see
/// everyone's, everyone else their own.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` [`codes::TIME_TRACKING_DISABLED`];
/// `Invalid` on `user` (`unknown`) and `cursor`.
pub async fn list_repository_time(
    ctx: &Ctx,
    actor: &Actor,
    input: ListRepositoryTime,
    page: PageRequest,
) -> Result<Page<RepositoryTime>, Error> {
    let before_id: Option<TimeEntryId> = page
        .cursor
        .as_ref()
        .map(|cursor| cursor.decode(TIMES_LIST))
        .transpose()?;
    let (granted, _) = readable(ctx, actor, &input.repo).await?;
    let me = actor.user_id().ok_or(Error::Unauthenticated)?;
    let settings = deps::settings(ctx.store().reader(), granted.row().id).await?;
    if !settings.time_tracking_enabled {
        return Err(Error::conflict(codes::TIME_TRACKING_DISABLED));
    }
    let admin = granted.level() == RepoAccess::Admin;
    let named: Option<UserId> = match &input.user {
        None => None,
        Some(UserRef::Id(id)) => Some(*id),
        Some(UserRef::Name(name)) => Some(
            user_store::get_by_lower_name(ctx.store().reader(), &name.to_ascii_lowercase())
                .await?
                .ok_or(Error::NotFound)?
                .id,
        ),
    };
    let user = if admin {
        named
    } else {
        if input.strict && named != Some(me) {
            return Err(Error::Forbidden);
        }
        Some(me)
    };
    let limit = page.limit();
    let rows = store::list_repository_times(
        ctx.store().reader(),
        &store::ListRepoTimes {
            repository_id: granted.row().id,
            user,
            since: input.since,
            before: input.before,
            after: before_id,
            limit: limit + 1,
        },
    )
    .await?;
    Ok(Page::from_probe(
        rows,
        limit,
        |row| Cursor::encode(TIMES_LIST, &row.id),
        |row| RepositoryTime {
            number: row.number,
            entry: TimeEntry {
                id: row.id,
                issue: row.issue_id,
                user: IssueUser::of(row.user_id, row.user_name, row.user_display_name),
                seconds: row.seconds,
                created_at: row.created_at,
            },
        },
    ))
}
