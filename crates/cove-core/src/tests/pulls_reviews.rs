//! Inline comments, reviews and review requests of pull requests (E11.8 to E11.10).

use super::pulls::{World, commit_to, put};
use super::repos::{Fixture, user};
use super::repos_access::make_user;
use crate::actor::Actor;
use crate::code_write::{self, DeleteBranch};
use crate::events::Event;
use crate::issues::{self, IssueRef, TimelineEvent};
use crate::pulls::{
    self, CreateReviewComment, DiffSide, DismissReason, DismissReview, ListReviewThreads, ReplyToThread,
    ReviewDecision, ReviewFilter, ReviewRequestChange, ReviewState, ReviewTarget, ReviewThread,
    ReviewVerdict, ReviewerState, SubmitReview, ThreadFilter, ThreadRef,
};
use crate::repos::{RepoRef, Role};
use crate::users::UserRef;
use crate::{Error, PageRequest, ReviewId, ReviewThreadId, UserId, codes};

const BASE: &str = "one\ntwo\nthree\n";
const FEATURE: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";

struct Reviews {
    w: World,
    bob: Actor,
    bob_id: UserId,
    /// The number of the pull request (from `feature`).
    n: i64,
}

impl Reviews {
    async fn new() -> Self {
        let w = World::new().await;
        w.branch("feature", "a.txt", FEATURE, "Extend a").await;
        let pull = w.open("feature").await;
        let bob_id = w.f.bob;
        Self {
            bob: user(bob_id, false),
            bob_id,
            n: pull.issue.number,
            w,
        }
    }

    fn pull(&self) -> IssueRef {
        IssueRef::new(self.w.repo.clone(), self.n)
    }

    async fn comment(&self, who: &Actor, review: Option<ReviewId>, line: u32, body: &str) -> ReviewThread {
        pulls::create_review_comment(
            self.w.ctx(),
            who,
            CreateReviewComment {
                pull: self.pull(),
                review,
                path: "a.txt".into(),
                side: DiffSide::New,
                line,
                start_line: None,
                commit: None,
                body: body.into(),
            },
        )
        .await
        .unwrap()
    }

    async fn threads(&self, who: &Actor, filter: ThreadFilter) -> Vec<ReviewThread> {
        pulls::list_review_threads(
            self.w.ctx(),
            who,
            ListReviewThreads {
                pull: self.pull(),
                filter,
                path: None,
            },
            PageRequest::first(),
        )
        .await
        .unwrap()
        .items
    }

    async fn thread(&self, who: &Actor, id: ReviewThreadId) -> ReviewThread {
        pulls::get_review_thread(
            self.w.ctx(),
            who,
            ThreadRef {
                pull: self.pull(),
                thread: id,
            },
        )
        .await
        .unwrap()
    }

    async fn start(&self, who: &Actor) -> pulls::Review {
        pulls::start_review(self.w.ctx(), who, ReviewTarget { pull: self.pull() })
            .await
            .unwrap()
    }

    async fn submit(&self, who: &Actor, verdict: ReviewVerdict, body: &str) -> Result<pulls::Review, Error> {
        pulls::submit_review(
            self.w.ctx(),
            who,
            SubmitReview {
                pull: self.pull(),
                review: None,
                verdict,
                body: body.into(),
            },
        )
        .await
    }

    async fn summary(&self) -> pulls::ReviewSummary {
        pulls::get_review_summary(self.w.ctx(), &self.w.alice, self.pull())
            .await
            .unwrap()
    }

    /// Pushes a new version of a.txt to `feature`.
    async fn push(&self, text: &str, message: &str) -> String {
        self.w.push("feature", "a.txt", text, message).await
    }

    async fn dismiss(&self, who: &Actor, review: ReviewId, message: &str) -> Result<pulls::Review, Error> {
        pulls::dismiss_review(
            self.w.ctx(),
            who,
            DismissReview {
                pull: self.pull(),
                review,
                message: message.into(),
            },
        )
        .await
    }

    async fn ask(
        &self,
        who: &Actor,
        users: Vec<UserRef>,
        teams: Vec<String>,
    ) -> Result<Vec<pulls::ReviewRequestView>, Error> {
        pulls::request_reviews(
            self.w.ctx(),
            who,
            ReviewRequestChange {
                pull: self.pull(),
                users,
                teams,
            },
        )
        .await
    }

    async fn listed(&self, filter: Option<ReviewFilter>) -> Vec<i64> {
        let mut query = pulls::ListPullRequests::in_repo(self.w.repo.clone());
        query.review = filter;
        let mut numbers: Vec<i64> =
            pulls::list_pull_requests(self.w.ctx(), &self.w.alice, query, PageRequest::first())
                .await
                .unwrap()
                .items
                .into_iter()
                .map(|p| p.listed.issue.number)
                .collect();
        numbers.sort_unstable();
        numbers
    }

    fn lines(thread: &ReviewThread) -> (u32, u32) {
        (thread.start_line, thread.line)
    }
}

// ---------------------------------------------------------------------------------------------------
// E11.8: placement

#[tokio::test]
async fn a_comment_follows_its_lines_through_pushes_and_goes_outdated_when_they_change() {
    let r = Reviews::new().await;
    let t5 = r.comment(&r.bob, None, 5, "five?").await;
    r.comment(&r.bob, None, 7, "seven?").await;
    let range = pulls::create_review_comment(
        r.w.ctx(),
        &r.bob,
        CreateReviewComment {
            pull: r.pull(),
            review: None,
            path: "a.txt".into(),
            side: DiffSide::New,
            line: 6,
            start_line: Some(5),
            commit: None,
            body: "these two".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(Reviews::lines(&t5), (5, 5));
    assert_eq!(Reviews::lines(&range), (5, 6));
    // The code context: two lines before and the line itself, as the file was.
    assert_eq!(t5.code.first_line, 3);
    assert_eq!(t5.code.lines, ["three", "four", "five"]);
    assert!(!t5.outdated);
    assert_eq!(t5.comments.len(), 1);
    assert!(!t5.comments[0].pending);

    // A line inserted above: everything moves down by one.
    let with_zero = format!("zero\n{FEATURE}");
    r.push(&with_zero, "Add zero").await;
    let after = r.threads(&r.bob, ThreadFilter::All).await;
    assert_eq!(after.len(), 3);
    assert_eq!(Reviews::lines(&after[0]), (6, 6));
    assert_eq!(Reviews::lines(&after[1]), (8, 8));
    assert_eq!(Reviews::lines(&after[2]), (6, 7));
    assert!(after.iter().all(|t| !t.outdated));
    // The snapshot did not move with the lines.
    assert_eq!(after[0].code.lines, ["three", "four", "five"]);
    assert_eq!(after[0].original.start_line, 5);

    // A line below the comments changes: nothing happens to them. Line "five" changes: the thread of
    // line five and the range with it are outdated, "seven" is not.
    let edited = with_zero.replace("five", "FIVE");
    r.push(&edited, "Shout five").await;
    let after = r.threads(&r.bob, ThreadFilter::All).await;
    assert!(after[0].outdated, "{after:?}");
    assert!(after[2].outdated);
    assert!(!after[1].outdated);
    assert_eq!(Reviews::lines(&after[1]), (8, 8));
    // An outdated thread keeps its last place and its snapshot.
    assert_eq!(Reviews::lines(&after[0]), (6, 6));
    assert_eq!(after[0].code.lines, ["three", "four", "five"]);
    assert_eq!(r.threads(&r.bob, ThreadFilter::Outdated).await.len(), 2);
    assert_eq!(r.threads(&r.bob, ThreadFilter::Unresolved).await.len(), 3);

    // Outdated threads stay outdated and are not moved again; the others move on.
    r.push(&format!("minus\n{edited}"), "Another line").await;
    let after = r.threads(&r.bob, ThreadFilter::All).await;
    assert_eq!(Reviews::lines(&after[0]), (6, 6));
    assert_eq!(Reviews::lines(&after[1]), (9, 9));
    let now = r.w.get(r.n).await;
    assert_eq!(after[1].anchor_commit, now.head_commit);

    // A line inserted in the middle of the file moves only what follows it.
    let current = format!("minus\n{edited}");
    let mut lines: Vec<&str> = current.lines().collect();
    lines.insert(4, "ins");
    r.push(&format!("{}\n", lines.join("\n")), "Insert in the middle")
        .await;
    let after = r.threads(&r.bob, ThreadFilter::All).await;
    assert_eq!(Reviews::lines(&after[1]), (10, 10));
    assert!(!after[1].outdated);
}

#[tokio::test]
async fn threads_survive_a_force_push_and_a_rebase_onto_a_new_base() {
    let r = Reviews::new().await;
    // The old side: line 2 ("two") is changed by the pull request (here: replaced by "TWO").
    let changed = FEATURE.replace("two", "TWO");
    r.push(&changed, "Change two").await;
    let new_side = r.comment(&r.bob, None, 4, "four?").await;
    let old_side = pulls::create_review_comment(
        r.w.ctx(),
        &r.bob,
        CreateReviewComment {
            pull: r.pull(),
            review: None,
            path: "a.txt".into(),
            side: DiffSide::Old,
            line: 2,
            start_line: None,
            commit: None,
            body: "why not two?".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(old_side.code.lines, ["one", "two"]);
    assert_eq!(old_side.anchor_commit, r.w.main);

    // The base moves: two lines are put in front of a.txt on main, and the head branch is made again
    // on top of it (a rebase, as a force push shows it).
    let new_base =
        r.w.push("main", "a.txt", &format!("x\ny\n{BASE}"), "Prefix")
            .await;
    code_write::delete_branch(
        r.w.ctx(),
        &r.w.alice,
        DeleteBranch {
            repo: r.w.repo.clone(),
            name: "feature".into(),
            expected_tip: None,
        },
    )
    .await
    .unwrap();
    commit_to(
        r.w.ctx(),
        &r.w.alice,
        &r.w.repo,
        "feature",
        Some("main"),
        vec![put("a.txt", &format!("x\ny\n{changed}"))],
        "Rebased",
    )
    .await;
    let pull = r.w.get(r.n).await;
    assert_eq!(pull.base_commit, new_base);
    assert_eq!(pull.merge_base.as_deref(), Some(new_base.as_str()));
    let timeline = r.w.timeline(r.n).await;
    assert!(
        timeline
            .iter()
            .any(|e| matches!(e, TimelineEvent::PullForcePushed { .. }))
    );

    let moved_new = r.thread(&r.bob, new_side.id).await;
    let moved_old = r.thread(&r.bob, old_side.id).await;
    // "four" was line 4 and is line 6 now; the old "two" was line 2 of the old merge base, line 4 of the new.
    assert!(!moved_new.outdated);
    assert_eq!(Reviews::lines(&moved_new), (6, 6));
    assert_eq!(moved_new.anchor_commit, pull.head_commit);
    assert!(!moved_old.outdated);
    assert_eq!(Reviews::lines(&moved_old), (4, 4));
    assert_eq!(moved_old.anchor_commit, new_base);
    assert_eq!(moved_old.code.lines, ["one", "two"]);

    // A rewrite that drops the line makes the thread outdated; the file going away does too.
    r.w.push("feature", "a.txt", "x\ny\none\nTWO\nthree\nfive\n", "Drop four")
        .await;
    assert!(r.thread(&r.bob, new_side.id).await.outdated);
    assert!(!r.thread(&r.bob, old_side.id).await.outdated);
}

#[tokio::test]
async fn comments_are_checked_against_the_diff_and_the_file() {
    let r = Reviews::new().await;
    let make = |path: &str, side: DiffSide, line: u32, start: Option<u32>| CreateReviewComment {
        pull: r.pull(),
        review: None,
        path: path.into(),
        side,
        line,
        start_line: start,
        commit: None,
        body: "x".into(),
    };
    let w = r.w.ctx();
    // A file the pull request does not change.
    assert_eq!(
        pulls::create_review_comment(w, &r.bob, make("README.md", DiffSide::New, 1, None)).await,
        Err(Error::invalid("path", pulls::codes::NOT_IN_DIFF))
    );
    // Past the end of the file; a range backwards; line 0.
    assert_eq!(
        pulls::create_review_comment(w, &r.bob, make("a.txt", DiffSide::New, 8, None)).await,
        Err(Error::invalid("line", codes::OUT_OF_RANGE))
    );
    assert_eq!(
        pulls::create_review_comment(w, &r.bob, make("a.txt", DiffSide::New, 3, Some(4))).await,
        Err(Error::invalid("line", codes::INVALID))
    );
    assert_eq!(
        pulls::create_review_comment(w, &r.bob, make("a.txt", DiffSide::New, 0, None)).await,
        Err(Error::invalid("line", codes::INVALID))
    );
    // The old side has only three lines.
    assert_eq!(
        pulls::create_review_comment(w, &r.bob, make("a.txt", DiffSide::Old, 5, None)).await,
        Err(Error::invalid("line", codes::OUT_OF_RANGE))
    );
    // A new file has no old side.
    r.w.push("feature", "new.txt", "n\n", "New file").await;
    assert_eq!(
        pulls::create_review_comment(w, &r.bob, make("new.txt", DiffSide::Old, 1, None)).await,
        Err(Error::invalid("path", pulls::codes::NOT_IN_DIFF))
    );
    // A blank text, and anonymous visitors.
    let mut blank = make("a.txt", DiffSide::New, 1, None);
    blank.body = "  ".into();
    assert_eq!(
        pulls::create_review_comment(w, &r.bob, blank).await,
        Err(Error::invalid("body", codes::REQUIRED))
    );
    assert_eq!(
        pulls::create_review_comment(w, &Actor::Anonymous, make("a.txt", DiffSide::New, 1, None)).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn a_comment_made_on_an_older_commit_is_moved_to_the_head_at_once() {
    let r = Reviews::new().await;
    let before = r.w.get(r.n).await.head_commit;
    r.push(&format!("zero\n{FEATURE}"), "Add zero").await;
    let thread = pulls::create_review_comment(
        r.w.ctx(),
        &r.bob,
        CreateReviewComment {
            pull: r.pull(),
            review: None,
            path: "a.txt".into(),
            side: DiffSide::New,
            line: 5,
            start_line: None,
            commit: Some(before.clone()),
            body: "on the old version".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(thread.original.commit, before);
    assert_eq!(thread.original.start_line, 5);
    assert_eq!(Reviews::lines(&thread), (6, 6));
    assert_eq!(thread.code.lines, ["three", "four", "five"]);
    assert!(!thread.outdated);
}

#[tokio::test]
async fn threads_resolve_reopen_and_collect_replies() {
    let r = Reviews::new().await;
    let carol = make_user(&r.w.f, "carol").await;
    let carol = user(carol, false);
    let thread = r.comment(&r.bob, None, 4, "first").await;
    let ctx = r.w.ctx();
    let reply = pulls::reply_to_thread(
        ctx,
        &r.w.alice,
        ReplyToThread {
            pull: r.pull(),
            thread: thread.id,
            review: None,
            body: "answer".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(reply.comments.len(), 2);
    assert_eq!(reply.comments[1].author.as_ref().unwrap().name, "alice");
    // A reply outside a review shows in the timeline with the code.
    let timeline = r.w.timeline(r.n).await;
    assert!(
        timeline.iter().any(|e| matches!(e,
            TimelineEvent::ReviewReply { thread: Some(t) }
                if t.comments.len() == 1 && t.comments[0].body == "answer" && t.code.lines.last().map(String::as_str) == Some("four"))),
        "{timeline:?}"
    );

    // Resolving: the author of the thread, the author of the pull request, writers; a stranger may not.
    let input = ThreadRef {
        pull: r.pull(),
        thread: thread.id,
    };
    assert_eq!(
        pulls::resolve_thread(ctx, &carol, input.clone()).await,
        Err(Error::Forbidden)
    );
    let resolved = pulls::resolve_thread(ctx, &r.w.alice, input.clone())
        .await
        .unwrap();
    assert_eq!(
        resolved.resolved.as_ref().unwrap().by.as_ref().unwrap().name,
        "alice"
    );
    assert_eq!(r.threads(&r.bob, ThreadFilter::Resolved).await.len(), 1);
    assert!(r.threads(&r.bob, ThreadFilter::Unresolved).await.is_empty());
    // Resolving again changes nothing (no second event).
    r.w.f.take_events();
    pulls::resolve_thread(ctx, &r.w.alice, input.clone())
        .await
        .unwrap();
    assert!(r.w.f.take_events().is_empty());
    let reopened = pulls::reopen_thread(ctx, &r.bob, input).await.unwrap();
    assert!(reopened.resolved.is_none());
    assert!(
        r.w.f
            .take_events()
            .iter()
            .any(|e| matches!(e.event, Event::PullThreadReopened(_)))
    );
}

// ---------------------------------------------------------------------------------------------------
// E11.9: reviews

#[tokio::test]
async fn a_pending_review_is_private_until_it_is_submitted() {
    let r = Reviews::new().await;
    let started = r.start(&r.bob).await;
    assert_eq!(started.state, ReviewState::Pending);
    // Starting again returns the same review.
    assert_eq!(r.start(&r.bob).await.id, started.id);
    let thread = r.comment(&r.bob, None, 5, "pending comment").await;
    assert!(thread.comments[0].pending);
    assert_eq!(thread.comments[0].review, Some(started.id));

    // Nobody else sees the thread, the review or any event about it.
    assert!(r.threads(&r.w.alice, ThreadFilter::All).await.is_empty());
    assert_eq!(
        pulls::get_review_thread(
            r.w.ctx(),
            &r.w.alice,
            ThreadRef {
                pull: r.pull(),
                thread: thread.id
            }
        )
        .await,
        Err(Error::NotFound)
    );
    let alice_reviews = pulls::list_reviews(r.w.ctx(), &r.w.alice, r.pull(), PageRequest::first())
        .await
        .unwrap();
    assert!(alice_reviews.items.is_empty());
    let bob_reviews = pulls::list_reviews(r.w.ctx(), &r.bob, r.pull(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(bob_reviews.items.len(), 1);
    assert!(
        !r.w.timeline(r.n)
            .await
            .iter()
            .any(|e| matches!(e, TimelineEvent::ReviewSubmitted { .. }))
    );
    // A reply of the owner to a thread she cannot see, and a review of someone else, are not found.
    assert_eq!(
        pulls::reply_to_thread(
            r.w.ctx(),
            &r.w.alice,
            ReplyToThread {
                pull: r.pull(),
                thread: thread.id,
                review: None,
                body: "x".into()
            }
        )
        .await,
        Err(Error::NotFound)
    );
    assert_eq!(
        pulls::create_review_comment(
            r.w.ctx(),
            &r.w.alice,
            CreateReviewComment {
                pull: r.pull(),
                review: Some(started.id),
                path: "a.txt".into(),
                side: DiffSide::New,
                line: 1,
                start_line: None,
                commit: None,
                body: "x".into()
            }
        )
        .await,
        Err(Error::NotFound)
    );

    r.w.f.take_events();
    let done = r
        .submit(&r.bob, ReviewVerdict::RequestChanges, "Please fix")
        .await
        .unwrap();
    assert_eq!(done.state, ReviewState::ChangesRequested);
    assert_eq!(done.comment_count, 1);
    assert_eq!(done.body, "Please fix");
    assert_eq!(done.commit_id, r.w.get(r.n).await.head_commit);
    assert!(
        r.w.f
            .take_events()
            .iter()
            .any(|e| matches!(&e.event, Event::PullReviewSubmitted(s) if s.state == "changes_requested"))
    );
    // Now everybody sees the thread, the review and the timeline entry with the code.
    let seen = r.threads(&r.w.alice, ThreadFilter::All).await;
    assert_eq!(seen.len(), 1);
    assert!(!seen[0].comments[0].pending);
    let timeline = r.w.timeline(r.n).await;
    let entry = timeline
        .iter()
        .find_map(|e| match e {
            TimelineEvent::ReviewSubmitted {
                state,
                body,
                threads,
                dismissed,
                ..
            } => Some((*state, body.clone(), threads.clone(), *dismissed)),
            _ => None,
        })
        .expect("a review entry");
    assert_eq!(entry.0, ReviewState::ChangesRequested);
    assert_eq!(entry.1, "Please fix");
    assert!(!entry.3);
    assert_eq!(entry.2.len(), 1);
    assert_eq!(entry.2[0].path, "a.txt");
    assert_eq!(entry.2[0].code.lines, ["three", "four", "five"]);
    assert_eq!(entry.2[0].comments[0].body, "pending comment");
    // A submitted review cannot be submitted again; the next one starts fresh.
    assert_ne!(r.start(&r.bob).await.id, started.id);
}

#[tokio::test]
async fn a_single_comment_is_published_at_once_as_a_review_of_its_own() {
    let r = Reviews::new().await;
    r.w.f.take_events();
    let thread = r.comment(&r.bob, None, 2, "single").await;
    assert!(!thread.comments[0].pending);
    let events = r.w.f.take_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(&e.event, Event::PullReviewSubmitted(s) if s.state == "commented"))
    );
    // It is a review in the list, and Alice sees it.
    let list = pulls::list_reviews(r.w.ctx(), &r.w.alice, r.pull(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].state, ReviewState::Commented);
    assert_eq!(list.items[0].comment_count, 1);
}

#[tokio::test]
async fn the_review_state_machine_and_the_summary() {
    let r = Reviews::new().await;
    let carol_id = make_user(&r.w.f, "carol").await;
    let carol = user(carol_id, false);
    let ctx = r.w.ctx();

    // Nothing decided yet.
    let summary = r.summary().await;
    assert_eq!(summary.decision, ReviewDecision::ReviewRequired);
    assert!(summary.reviewers.is_empty());

    // Rules of submitting: the author may only comment; a change request and a comment need a text or
    // an inline comment; approving needs neither.
    assert_eq!(
        r.submit(&r.w.alice, ReviewVerdict::Approve, "lgtm").await,
        Err(Error::conflict(pulls::codes::OWN_PULL_REQUEST))
    );
    assert_eq!(
        r.submit(&r.w.alice, ReviewVerdict::RequestChanges, "no").await,
        Err(Error::conflict(pulls::codes::OWN_PULL_REQUEST))
    );
    assert_eq!(
        r.submit(&r.bob, ReviewVerdict::RequestChanges, " ").await,
        Err(Error::invalid("body", codes::REQUIRED))
    );
    assert_eq!(
        r.submit(&r.bob, ReviewVerdict::Comment, "").await,
        Err(Error::invalid("body", codes::REQUIRED))
    );
    r.submit(&r.w.alice, ReviewVerdict::Comment, "A note")
        .await
        .unwrap();

    // Bob asks for changes, carol approves: changes requested wins.
    r.submit(&r.bob, ReviewVerdict::RequestChanges, "Fix it")
        .await
        .unwrap();
    r.submit(&carol, ReviewVerdict::Approve, "").await.unwrap();
    let summary = r.summary().await;
    assert_eq!(summary.decision, ReviewDecision::ChangesRequested);
    assert_eq!((summary.approvals, summary.changes_requested), (1, 1));
    let by_name = |s: &pulls::ReviewSummary, name: &str| {
        s.reviewers
            .iter()
            .find(|x| x.reviewer.as_ref().unwrap().name == name)
            .unwrap()
            .clone()
    };
    assert_eq!(by_name(&summary, "bob").state, ReviewerState::ChangesRequested);
    assert_eq!(by_name(&summary, "carol").state, ReviewerState::Approved);
    assert_eq!(by_name(&summary, "alice").state, ReviewerState::Commented);

    // A later comment review of bob does not take back his change request; his approval does.
    r.submit(&r.bob, ReviewVerdict::Comment, "still thinking")
        .await
        .unwrap();
    assert_eq!(r.summary().await.decision, ReviewDecision::ChangesRequested);
    r.submit(&r.bob, ReviewVerdict::Approve, "better").await.unwrap();
    let summary = r.summary().await;
    assert_eq!(summary.decision, ReviewDecision::Approved);
    assert_eq!((summary.approvals, summary.changes_requested), (2, 0));

    // Dismissal: maintainers only, with a message; only decisive reviews, once.
    let reviews = pulls::list_reviews(ctx, &r.w.alice, r.pull(), PageRequest::first())
        .await
        .unwrap()
        .items;
    let approval = reviews
        .iter()
        .find(|x| x.state == ReviewState::Approved && x.reviewer.as_ref().unwrap().name == "carol")
        .unwrap()
        .clone();
    let note = reviews
        .iter()
        .find(|x| x.state == ReviewState::Commented)
        .unwrap()
        .clone();
    assert_eq!(r.dismiss(&r.bob, approval.id, "no").await, Err(Error::Forbidden));
    assert_eq!(
        r.dismiss(&r.w.alice, approval.id, "").await,
        Err(Error::invalid("message", codes::REQUIRED))
    );
    assert_eq!(
        r.dismiss(&r.w.alice, note.id, "x").await,
        Err(Error::conflict(pulls::codes::NOT_DISMISSABLE))
    );
    r.w.f.take_events();
    let dismissed = r.dismiss(&r.w.alice, approval.id, "obsolete").await.unwrap();
    let dismissal = dismissed.dismissal.unwrap();
    assert_eq!(dismissal.message, "obsolete");
    assert_eq!(dismissal.reason, DismissReason::Manual);
    assert_eq!(
        dismissed.state,
        ReviewState::Approved,
        "the verdict stays readable"
    );
    assert!(
        r.w.f
            .take_events()
            .iter()
            .any(|e| matches!(e.event, Event::PullReviewDismissed(_)))
    );
    assert_eq!(
        r.dismiss(&r.w.alice, approval.id, "again").await,
        Err(Error::conflict(pulls::codes::ALREADY_DISMISSED))
    );
    let summary = r.summary().await;
    assert_eq!(summary.approvals, 1);
    assert_eq!(by_name(&summary, "carol").state, ReviewerState::Dismissed);
    // Everyone else's dismissal leaves nothing: back to "review required".
    let bob_approval = reviews
        .iter()
        .find(|x| x.state == ReviewState::Approved && x.reviewer.as_ref().unwrap().name == "bob")
        .unwrap();
    r.dismiss(&r.w.alice, bob_approval.id, "also obsolete")
        .await
        .unwrap();
    assert_eq!(r.summary().await.decision, ReviewDecision::ReviewRequired);
    assert!(
        r.w.timeline(r.n)
            .await
            .iter()
            .any(|e| matches!(e, TimelineEvent::ReviewDismissed { message, .. } if message == "obsolete"))
    );

    // A closed pull request takes no new review.
    issues::close_issue(ctx, &r.w.alice, r.pull(), issues::StateReason::NotPlanned)
        .await
        .unwrap();
    assert_eq!(
        r.submit(&r.bob, ReviewVerdict::Approve, "").await,
        Err(Error::conflict(pulls::codes::NOT_OPEN))
    );
}

#[tokio::test]
async fn a_discarded_review_leaves_nothing_behind() {
    let r = Reviews::new().await;
    r.start(&r.bob).await;
    r.comment(&r.bob, None, 4, "draft thought").await;
    assert_eq!(r.threads(&r.bob, ThreadFilter::All).await.len(), 1);
    pulls::discard_review(r.w.ctx(), &r.bob, ReviewTarget { pull: r.pull() })
        .await
        .unwrap();
    assert!(r.threads(&r.bob, ThreadFilter::All).await.is_empty());
    assert_eq!(
        pulls::discard_review(r.w.ctx(), &r.bob, ReviewTarget { pull: r.pull() }).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn stale_approvals_are_dismissed_by_a_push_when_the_setting_is_on() {
    let r = Reviews::new().await;
    let ctx = r.w.ctx();
    assert!(
        !pulls::get_review_settings(ctx, &r.w.alice, r.w.repo.clone())
            .await
            .unwrap()
            .dismiss_stale_approvals
    );
    r.submit(&r.bob, ReviewVerdict::Approve, "").await.unwrap();
    // Off: a push leaves the approval, marked stale in the summary.
    r.push(&format!("zero\n{FEATURE}"), "More").await;
    let summary = r.summary().await;
    assert_eq!(summary.decision, ReviewDecision::Approved);
    assert!(summary.reviewers[0].stale);

    // Only repository admins change the setting.
    assert_eq!(
        pulls::set_review_settings(
            ctx,
            &r.bob,
            r.w.repo.clone(),
            pulls::ReviewSettings {
                dismiss_stale_approvals: true
            }
        )
        .await,
        Err(Error::Forbidden)
    );
    pulls::set_review_settings(
        ctx,
        &r.w.alice,
        r.w.repo.clone(),
        pulls::ReviewSettings {
            dismiss_stale_approvals: true,
        },
    )
    .await
    .unwrap();
    // An approval of the current head survives; the next push dismisses it.
    r.submit(&r.bob, ReviewVerdict::Approve, "again").await.unwrap();
    assert_eq!(r.summary().await.decision, ReviewDecision::Approved);
    r.w.f.take_events();
    r.push(&format!("more\nzero\n{FEATURE}"), "Even more").await;
    let summary = r.summary().await;
    assert_eq!(summary.decision, ReviewDecision::ReviewRequired);
    assert_eq!(summary.reviewers[0].state, ReviewerState::Dismissed);
    let reviews = pulls::list_reviews(ctx, &r.w.alice, r.pull(), PageRequest::first())
        .await
        .unwrap()
        .items;
    // The first approval was dismissed by the push as well (it was about an older head).
    let reasons: Vec<_> = reviews
        .iter()
        .map(|x| x.dismissal.as_ref().map(|d| (d.reason, d.by.is_none())))
        .collect();
    assert_eq!(
        reasons,
        [
            Some((DismissReason::Stale, true)),
            Some((DismissReason::Stale, true))
        ]
    );
    assert!(
        r.w.f
            .take_events()
            .iter()
            .any(|e| matches!(e.event, Event::PullReviewDismissed(_)))
    );
    assert!(r.w.timeline(r.n).await.iter().any(|e| matches!(
        e,
        TimelineEvent::ReviewDismissed {
            reason: DismissReason::Stale,
            ..
        }
    )));
}

#[tokio::test]
async fn the_review_filters_of_the_pull_request_list() {
    let r = Reviews::new().await;
    // Two more pull requests.
    r.w.branch("second", "s.txt", "s\n", "Second").await;
    r.w.branch("third", "t.txt", "t\n", "Third").await;
    let second = r.w.open("second").await.issue.number;
    let third = r.w.open("third").await.issue.number;
    let ctx = r.w.ctx();
    let carol = user(make_user(&r.w.f, "carol").await, false);
    let reviewed = |n: i64, who: &Actor, verdict: ReviewVerdict, body: &str| {
        let pull = IssueRef::new(r.w.repo.clone(), n);
        let body = body.to_owned();
        let who = who.clone();
        async move {
            pulls::submit_review(
                ctx,
                &who,
                SubmitReview {
                    pull,
                    review: None,
                    verdict,
                    body,
                },
            )
            .await
            .unwrap()
        }
    };
    reviewed(r.n, &r.bob, ReviewVerdict::Approve, "").await;
    reviewed(second, &r.bob, ReviewVerdict::RequestChanges, "no").await;
    reviewed(second, &carol, ReviewVerdict::Approve, "").await;
    assert_eq!(r.listed(None).await, [r.n, second, third]);
    assert_eq!(r.listed(Some(ReviewFilter::Approved)).await, [r.n]);
    assert_eq!(r.listed(Some(ReviewFilter::ChangesRequested)).await, [second]);
    assert_eq!(r.listed(Some(ReviewFilter::ReviewRequired)).await, [third]);
    // Bob changes his mind on the second: his latest decisive review counts.
    reviewed(second, &r.bob, ReviewVerdict::Approve, "").await;
    assert_eq!(r.listed(Some(ReviewFilter::Approved)).await, [r.n, second]);
    assert!(r.listed(Some(ReviewFilter::ChangesRequested)).await.is_empty());
}

// ---------------------------------------------------------------------------------------------------
// E11.10: review requests

#[tokio::test]
async fn review_requests_are_made_answered_and_made_again() {
    let r = Reviews::new().await;
    let ctx = r.w.ctx();
    let carol_id = make_user(&r.w.f, "carol").await;
    // Whoever may not change the pull request cannot ask; the author may; nobody asks the author.
    assert_eq!(
        r.ask(&r.bob, vec![UserRef::Name("carol".into())], vec![]).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        r.ask(&r.w.alice, vec![UserRef::Name("alice".into())], vec![])
            .await,
        Err(Error::invalid("users", pulls::codes::OWN_PULL_REQUEST))
    );
    assert_eq!(
        r.ask(&r.w.alice, vec![UserRef::Name("nobody".into())], vec![])
            .await,
        Err(Error::invalid("users", codes::UNKNOWN))
    );
    assert_eq!(
        r.ask(&r.w.alice, vec![], vec![]).await,
        Err(Error::invalid("users", codes::REQUIRED))
    );
    assert_eq!(
        r.ask(&r.w.alice, vec![], vec!["devs".into()]).await,
        Err(Error::invalid("teams", codes::UNKNOWN))
    );

    r.w.f.take_events();
    let open = r
        .ask(
            &r.w.alice,
            vec![UserRef::Name("bob".into()), UserRef::Id(carol_id)],
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(open.len(), 2);
    let events = r.w.f.take_events();
    let requested: Vec<UserId> = events
        .iter()
        .filter_map(|e| match &e.event {
            Event::PullReviewRequested(q) => Some(q.user),
            _ => None,
        })
        .collect();
    assert_eq!(requested, [r.bob_id, carol_id]);
    // Asking again changes nothing and notifies nobody.
    assert_eq!(
        r.ask(&r.w.alice, vec![UserRef::Name("bob".into())], vec![])
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(r.w.f.take_events().is_empty());

    // The summary lists them; reviewing ends the request.
    assert_eq!(r.summary().await.requested.len(), 2);
    r.submit(&r.bob, ReviewVerdict::RequestChanges, "Changes please")
        .await
        .unwrap();
    let summary = r.summary().await;
    assert_eq!(summary.requested.len(), 1);
    assert_eq!(summary.requested[0].user.as_ref().unwrap().name, "carol");

    // After changes the author asks bob again: a new request and a new notification.
    r.push(&format!("zero\n{FEATURE}"), "Fixed").await;
    r.w.f.take_events();
    let open = r
        .ask(&r.w.alice, vec![UserRef::Name("bob".into())], vec![])
        .await
        .unwrap();
    assert_eq!(open.len(), 2);
    assert_eq!(r.w.f.take_events().len(), 1);
    let timeline = r.w.timeline(r.n).await;
    let asked = timeline
        .iter()
        .filter(|e| matches!(e, TimelineEvent::ReviewRequested { reviewer: Some(u), .. } if u.name == "bob"))
        .count();
    assert_eq!(asked, 2);

    // Taking a request back.
    let open = pulls::remove_review_requests(
        ctx,
        &r.w.alice,
        ReviewRequestChange {
            pull: r.pull(),
            users: vec![UserRef::Name("carol".into())],
            teams: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(open.len(), 1);
    assert!(r.w.timeline(r.n).await.iter().any(
        |e| matches!(e, TimelineEvent::ReviewRequestRemoved { reviewer: Some(u), .. } if u.name == "carol")
    ));

    // The filter "review requested from me".
    let mine = |who: &Actor| {
        let mut query = pulls::ListPullRequests::in_repo(r.w.repo.clone());
        query.review_requested_from_me = true;
        let who = who.clone();
        async move {
            pulls::list_pull_requests(ctx, &who, query, PageRequest::first())
                .await
                .map(|p| p.items.len())
        }
    };
    assert_eq!(mine(&r.bob).await, Ok(1));
    assert_eq!(mine(&r.w.alice).await, Ok(0));
    assert_eq!(mine(&Actor::Anonymous).await, Err(Error::Unauthenticated));
}

#[tokio::test]
async fn someone_without_access_cannot_be_asked_to_review() {
    let w = World::new().await;
    // A private repository: carol has no access.
    let private =
        w.f.create(w.f.alice, "secret", crate::repos::Visibility::Private)
            .await;
    let repo = RepoRef::Id(private.id);
    commit_to(
        w.ctx(),
        &w.alice,
        &repo,
        "main",
        None,
        vec![put("a.txt", "a\n")],
        "Start",
    )
    .await;
    commit_to(
        w.ctx(),
        &w.alice,
        &repo,
        "topic",
        Some("main"),
        vec![put("a.txt", "b\n")],
        "Change",
    )
    .await;
    let pull = pulls::create_pull_request(
        w.ctx(),
        &w.alice,
        pulls::CreatePullRequest {
            repo: repo.clone(),
            head_repo: None,
            head: "topic".into(),
            base: None,
            title: None,
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap();
    let carol = make_user(&w.f, "carol").await;
    let input = |user: UserRef| ReviewRequestChange {
        pull: IssueRef::new(repo.clone(), pull.issue.number),
        users: vec![user],
        teams: vec![],
    };
    assert_eq!(
        pulls::request_reviews(w.ctx(), &w.alice, input(UserRef::Id(carol))).await,
        Err(Error::invalid("users", pulls::codes::NOT_REQUESTABLE))
    );
    super::repos_access::collaborate(&w.f, private.id, carol, Role::Read).await;
    assert_eq!(
        pulls::request_reviews(w.ctx(), &w.alice, input(UserRef::Id(carol)))
            .await
            .unwrap()
            .len(),
        1
    );
}

// ---------------------------------------------------------------------------------------------------
// Notifications

#[tokio::test]
async fn reviews_and_review_requests_notify_like_comments() {
    use crate::notifications::{self, NotificationFilter, NotificationState};
    let f = Fixture::with_notifications().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", crate::repos::Visibility::Public).await;
    let repo_ref = RepoRef::Id(repo.id);
    commit_to(
        f.ctx(),
        &alice,
        &repo_ref,
        "main",
        None,
        vec![put("a.txt", "a\n")],
        "Start",
    )
    .await;
    commit_to(
        f.ctx(),
        &alice,
        &repo_ref,
        "topic",
        Some("main"),
        vec![put("a.txt", "b\n")],
        "Change",
    )
    .await;
    let pull = pulls::create_pull_request(
        f.ctx(),
        &alice,
        pulls::CreatePullRequest {
            repo: repo_ref.clone(),
            head_repo: None,
            head: "topic".into(),
            base: None,
            title: None,
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap();
    let pull_ref = IssueRef::new(repo_ref.clone(), pull.issue.number);
    let inbox = |who: UserId| {
        let f = &f;
        async move {
            f.settle().await;
            notifications::list_notifications(
                f.ctx(),
                &user(who, false),
                NotificationFilter {
                    state: NotificationState::All,
                    ..Default::default()
                },
                PageRequest::first(),
            )
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|n| format!("{}/{}", n.kind, n.reason.as_str()))
            .collect::<Vec<_>>()
        }
    };
    // Alice asks bob: he hears of it like of an assignment.
    pulls::request_reviews(
        f.ctx(),
        &alice,
        ReviewRequestChange {
            pull: pull_ref.clone(),
            users: vec![UserRef::Name("bob".into())],
            teams: vec![],
        },
    )
    .await
    .unwrap();
    assert_eq!(inbox(f.bob).await, ["pull_request.review_requested/assigned"]);
    // Bob's review is heard by alice like a comment.
    pulls::submit_review(
        f.ctx(),
        &bob,
        SubmitReview {
            pull: pull_ref,
            review: None,
            verdict: ReviewVerdict::Approve,
            body: "Nice, @alice".into(),
        },
    )
    .await
    .unwrap();
    let alice_inbox = inbox(f.alice).await;
    assert!(
        alice_inbox
            .iter()
            .any(|k| k.starts_with("pull_request.review_submitted/")),
        "{alice_inbox:?}"
    );
}

#[tokio::test]
async fn teams_of_the_owning_organization_can_be_asked_and_their_members_are_notified() {
    use crate::orgs::{self, CreateOrganization};
    use crate::repos::{self, CreateRepository, Visibility};
    use crate::teams::{self, CreateTeam, TeamMemberInput, TeamUnits, UnitAccess};
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    orgs::create_organization(
        f.ctx(),
        &alice,
        CreateOrganization {
            name: "acme".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo = repos::create_repository(
        f.ctx(),
        &alice,
        CreateRepository {
            owner: Some(UserRef::Name("acme".to_owned())),
            name: "lib".to_owned(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo_ref = RepoRef::Id(repo.id);
    commit_to(
        f.ctx(),
        &alice,
        &repo_ref,
        "main",
        None,
        vec![put("a.txt", "a\n")],
        "Start",
    )
    .await;
    commit_to(
        f.ctx(),
        &alice,
        &repo_ref,
        "topic",
        Some("main"),
        vec![put("a.txt", "b\n")],
        "Change",
    )
    .await;
    let pull = pulls::create_pull_request(
        f.ctx(),
        &alice,
        pulls::CreatePullRequest {
            repo: repo_ref.clone(),
            head_repo: None,
            head: "topic".into(),
            base: None,
            title: None,
            body: None,
            draft: false,
        },
    )
    .await
    .unwrap();
    let pull_ref = IssueRef::new(repo_ref.clone(), pull.issue.number);
    let mut devs = CreateTeam::new("acme", "devs", Role::Write);
    devs.includes_all_repositories = true;
    let devs = teams::create_team(f.ctx(), &alice, devs).await.unwrap();
    teams::add_team_member(
        f.ctx(),
        &alice,
        TeamMemberInput {
            team: devs.id.into(),
            user: f.bob.into(),
        },
    )
    .await
    .unwrap();
    // A team that does not reach the pull requests of the repository.
    let mut blind = CreateTeam::new("acme", "blind", Role::Read);
    blind.includes_all_repositories = true;
    blind.units = Some(TeamUnits {
        code: UnitAccess::Read,
        issues: UnitAccess::None,
        pull_requests: UnitAccess::None,
        ..Default::default()
    });
    teams::create_team(f.ctx(), &alice, blind).await.unwrap();

    let ask = |teams: Vec<&str>| {
        pulls::request_reviews(
            f.ctx(),
            &alice,
            ReviewRequestChange {
                pull: pull_ref.clone(),
                users: vec![],
                teams: teams.into_iter().map(str::to_owned).collect(),
            },
        )
    };
    assert_eq!(
        ask(vec!["blind"]).await,
        Err(Error::invalid("teams", pulls::codes::NOT_REQUESTABLE))
    );
    assert_eq!(
        ask(vec!["ghosts"]).await,
        Err(Error::invalid("teams", codes::UNKNOWN))
    );
    f.take_events();
    let open = ask(vec!["DEVS"]).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].team.as_ref().unwrap().name, "devs");
    let events = f.take_events();
    assert!(events.iter().any(
        |e| matches!(&e.event, Event::PullReviewRequested(q) if q.user == f.bob && q.team == Some(devs.id))
    ));
    // "Requested from me" includes the teams of the user.
    let mut query = pulls::ListPullRequests::in_repo(repo_ref.clone());
    query.review_requested_from_me = true;
    let bob = user(f.bob, false);
    let mine = pulls::list_pull_requests(f.ctx(), &bob, query, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(mine.items.len(), 1);
    // A review by a member answers the team's request.
    pulls::submit_review(
        f.ctx(),
        &bob,
        SubmitReview {
            pull: pull_ref.clone(),
            review: None,
            verdict: ReviewVerdict::Approve,
            body: String::new(),
        },
    )
    .await
    .unwrap();
    assert!(
        pulls::list_review_requests(f.ctx(), &alice, pull_ref)
            .await
            .unwrap()
            .is_empty()
    );
}
