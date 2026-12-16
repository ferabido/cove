//! The timeline entries of reviews (E11.8, E11.9): `review_submitted` with the threads of the review and
//! their code context, and `review_reply`.
//!
//! [`timeline_details`] reads, for one page of timeline rows, what those entries need (the reviews, the
//! comments they collected, the threads) in three queries, whatever the number of entries; [`Details::entry`]
//! builds the entry. Only submitted reviews and replies published at once have entries, so nothing here is
//! private to a reviewer.

use std::collections::HashMap;

use cove_store::ids::{ReviewCommentId, ReviewId, ReviewThreadId};
use cove_store::issues::TimelineRow;
use cove_store::reviews::{self as store, CommentRow, ReviewRow, ThreadRow};

use super::review_comments::{comment_of, timeline_thread};
use super::reviews::ReviewState;
use crate::ctx::Ctx;
use crate::error::Error;
use crate::issues::{IssueUser, TimelineEntry, TimelineEvent, kinds};

/// What the review entries of a page need.
#[derive(Default)]
pub(crate) struct Details {
    reviews: HashMap<ReviewId, ReviewRow>,
    comments: HashMap<ReviewId, Vec<CommentRow>>,
    threads: HashMap<ReviewThreadId, ThreadRow>,
    replies: HashMap<ReviewCommentId, CommentRow>,
}

/// Reads the details for the review entries among `rows`.
pub(crate) async fn timeline_details(ctx: &Ctx, rows: &[TimelineRow]) -> Result<Details, Error> {
    let review_ids: Vec<ReviewId> = rows
        .iter()
        .filter(|r| r.kind == kinds::REVIEW_SUBMITTED)
        .filter_map(|r| r.review_id)
        .collect();
    let reply_comments: Vec<ReviewCommentId> = rows
        .iter()
        .filter(|r| r.kind == kinds::REVIEW_REPLY)
        .filter_map(|r| r.new_value.as_deref()?.parse().ok().map(ReviewCommentId::new))
        .collect();
    let reply_threads: Vec<ReviewThreadId> = rows
        .iter()
        .filter(|r| r.kind == kinds::REVIEW_REPLY)
        .filter_map(|r| r.thread_id)
        .collect();
    let mut details = Details::default();
    if review_ids.is_empty() && reply_comments.is_empty() {
        return Ok(details);
    }
    let reader = ctx.store().reader();
    let mut thread_ids = reply_threads;
    for comment in store::comments_of_reviews(reader, &review_ids).await? {
        thread_ids.push(comment.thread_id);
        if let Some(review) = comment.review_id {
            details.comments.entry(review).or_default().push(comment);
        }
    }
    for comment in store::comments_by_ids(reader, &reply_comments).await? {
        details.replies.insert(comment.id, comment);
    }
    thread_ids.sort_by_key(|id| id.get());
    thread_ids.dedup();
    for thread in store::threads_by_ids(reader, &thread_ids).await? {
        details.threads.insert(thread.id, thread);
    }
    for review in store::reviews_by_ids(reader, &review_ids).await? {
        details.reviews.insert(review.id, review);
    }
    Ok(details)
}

impl Details {
    /// The entry of a `review_submitted` or `review_reply` row.
    pub(crate) fn entry(&self, row: TimelineRow) -> Result<TimelineEntry, Error> {
        let actor = IssueUser::of(
            row.actor_id,
            row.actor_name.clone(),
            row.actor_display_name.clone(),
        );
        let event = if row.kind == kinds::REVIEW_SUBMITTED {
            let review = row.review_id.and_then(|id| self.reviews.get(&id));
            let state = ReviewState::from_db(row.new_value.as_deref().unwrap_or("commented"))?;
            let mut threads: Vec<(ReviewThreadId, Vec<_>)> = Vec::new();
            for comment in row
                .review_id
                .and_then(|id| self.comments.get(&id))
                .into_iter()
                .flatten()
            {
                match threads.iter_mut().find(|(id, _)| *id == comment.thread_id) {
                    Some((_, list)) => list.push(comment_of(comment.clone())),
                    None => threads.push((comment.thread_id, vec![comment_of(comment.clone())])),
                }
            }
            TimelineEvent::ReviewSubmitted {
                review: row.review_id,
                state,
                body: row.body,
                commit: review.map(|r| r.commit_id.clone()).unwrap_or_default(),
                dismissed: review.is_some_and(|r| r.dismissed_at.is_some()),
                threads: threads
                    .into_iter()
                    .filter_map(|(id, comments)| {
                        self.threads
                            .get(&id)
                            .map(|thread| timeline_thread(thread, comments))
                    })
                    .collect(),
            }
        } else {
            let comment = row
                .new_value
                .as_deref()
                .and_then(|v| v.parse().ok())
                .and_then(|id| self.replies.get(&ReviewCommentId::new(id)))
                .cloned();
            let thread = row.thread_id.and_then(|id| self.threads.get(&id));
            TimelineEvent::ReviewReply {
                // Gone with its pull request only; the entry stays without code otherwise.
                thread: thread
                    .zip(comment)
                    .map(|(thread, comment)| timeline_thread(thread, vec![comment_of(comment)])),
            }
        };
        Ok(TimelineEntry {
            id: row.id,
            actor,
            created_at: row.created_at,
            event,
        })
    }
}
