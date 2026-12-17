//! Taking a dismissal back (E09.16): the review counts again.

use cove_store::repo_surface as surface;
use serde::Deserialize;

use super::reviews::{Review, load_pull, review_from_row};
use crate::actor::Actor;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::{IssueRef, policy};
use crate::repos::Unit;
use crate::repos::access::Resolver;

use cove_store::reviews as store;

/// Input of [`undismiss_review`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct UndismissReview {
    /// The pull request.
    pub pull: IssueRef,
    /// The review.
    pub review: cove_store::ids::ReviewId,
}

/// Takes back the dismissal of a review (maintainers: writers of the pull requests unit); the verdict
/// counts again. Publishes nothing: the timeline keeps the dismissal's entry.
///
/// Errors: `NotFound`, `Unauthenticated`, `Forbidden`; `Conflict` `repository_archived`,
/// `not_dismissed`.
pub async fn undismiss_review(ctx: &Ctx, actor: &Actor, input: UndismissReview) -> Result<Review, Error> {
    let mut uow = ctx.write(actor).await?;
    let mut resolver = Resolver::new(ctx, actor);
    let (granted, row, _pull) = load_pull(&mut uow, &mut resolver, &input.pull).await?;
    policy::organize(actor, &granted, Unit::PullRequests)?;
    let review = store::get_review(uow.tx(), row.id, input.review)
        .await?
        .ok_or(Error::NotFound)?;
    if review.dismissed_at.is_none() {
        return Err(Error::conflict("not_dismissed"));
    }
    let now = uow.now();
    surface::undismiss_review(uow.tx(), review.id, now).await?;
    let done = store::get_review(uow.tx(), row.id, review.id)
        .await?
        .ok_or(Error::Internal)?;
    let review = review_from_row(done)?;
    uow.commit().await?;
    Ok(review)
}
