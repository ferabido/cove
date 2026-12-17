//! Suggested changes (E11.30): a comment with a suggestion block, applied alone and in a batch.

use super::pulls::World;
use super::repos::user;
use crate::actor::Actor;
use crate::code::{self, ReadFile};
use crate::issues::IssueRef;
use crate::pulls::{self, ApplySuggestions, CreateReviewComment, DiffSide, ReviewThread};
use crate::repos::RepoRef;
use crate::{Error, codes};

const FILE: &str = "one\ntwo\nthree\nfour\nfive\nsix\n";

struct S {
    w: World,
    bob: Actor,
    n: i64,
}

impl S {
    async fn new() -> Self {
        let w = World::new().await;
        w.branch("feature", "a.txt", FILE, "Add a").await;
        let n = w.open("feature").await.issue.number;
        let bob = user(w.f.bob, false);
        Self { w, bob, n }
    }

    fn pull(&self) -> IssueRef {
        IssueRef::new(self.w.repo.clone(), self.n)
    }

    async fn suggest(&self, start: Option<u32>, line: u32, body: &str) -> ReviewThread {
        pulls::create_review_comment(
            self.w.ctx(),
            &self.bob,
            CreateReviewComment {
                pull: self.pull(),
                review: None,
                path: "a.txt".into(),
                side: DiffSide::New,
                line,
                start_line: start,
                commit: None,
                body: body.into(),
            },
        )
        .await
        .unwrap()
    }

    async fn apply(
        &self,
        who: &Actor,
        threads: &[&ReviewThread],
    ) -> Result<pulls::AppliedSuggestions, Error> {
        pulls::apply_suggestions(
            self.w.ctx(),
            who,
            ApplySuggestions {
                pull: self.pull(),
                comments: threads.iter().map(|t| t.comments[0].id).collect(),
                message: None,
            },
        )
        .await
    }

    async fn text(&self) -> String {
        code::read_file(
            self.w.ctx(),
            &self.w.alice,
            ReadFile {
                repo: RepoRef::name("alice", "demo"),
                rev: Some("feature".into()),
                path: "a.txt".into(),
                lines: None,
                max_bytes: None,
            },
        )
        .await
        .unwrap()
        .text
        .unwrap()
    }
}

#[tokio::test]
async fn one_suggestion_replaces_a_range_and_a_batch_is_one_commit() {
    let s = S::new().await;
    let single = s.suggest(None, 2, "Better:\n```suggestion\nTWO\n```").await;
    let range = s.suggest(Some(4), 5, "```suggestion\nfour and five\n```").await;
    let delete = s.suggest(None, 6, "Drop it.\n```suggestion\n```").await;
    let plain = s.suggest(None, 1, "just a remark").await;

    // No suggestion, a stranger without write access.
    assert_eq!(
        s.apply(&s.w.alice, &[&plain]).await.unwrap_err(),
        Error::invalid("comments", pulls::suggestion_codes::NO_SUGGESTION)
    );
    let before = s.w.get(s.n).await.head_commit;

    let done = s.apply(&s.w.alice, &[&single, &range, &delete]).await.unwrap();
    assert_eq!(done.applied, 3);
    assert_eq!(done.files, vec!["a.txt".to_owned()]);
    assert_eq!(s.text().await, "one\nTWO\nthree\nfour and five\n");
    let after = s.w.get(s.n).await;
    assert_ne!(after.head_commit, before);
    assert_eq!(after.head_commit, done.commit);

    // The lines changed: the threads are outdated, so they cannot be applied again.
    let again = s.apply(&s.w.alice, &[&single]).await;
    assert_eq!(
        again.unwrap_err(),
        Error::invalid("comments", pulls::suggestion_codes::SUGGESTION_OUTDATED)
    );
}

#[tokio::test]
async fn overlaps_and_missing_rights_are_refused_and_nothing_is_committed() {
    let s = S::new().await;
    let a = s.suggest(Some(2), 3, "```suggestion\nx\n```").await;
    let b = s.suggest(Some(3), 4, "```suggestion\ny\n```").await;
    let before = s.w.get(s.n).await.head_commit;
    assert_eq!(
        s.apply(&s.w.alice, &[&a, &b]).await.unwrap_err(),
        Error::invalid("comments", pulls::suggestion_codes::SUGGESTIONS_OVERLAP)
    );
    // Bob may read but not write.
    assert!(matches!(
        s.apply(&s.bob, &[&a]).await.unwrap_err(),
        Error::Forbidden | Error::NotFound
    ));
    assert_eq!(s.w.get(s.n).await.head_commit, before);
    assert_eq!(
        s.apply(&s.w.alice, &[]).await.unwrap_err(),
        Error::invalid("comments", codes::REQUIRED)
    );
}

#[tokio::test]
async fn a_push_after_the_comment_makes_the_suggestion_outdated() {
    let s = S::new().await;
    let a = s.suggest(None, 2, "```suggestion\nTWO\n```").await;
    s.w.push(
        "feature",
        "a.txt",
        "one\nchanged\nthree\nfour\nfive\nsix\n",
        "Edit",
    )
    .await;
    assert_eq!(
        s.apply(&s.w.alice, &[&a]).await.unwrap_err(),
        Error::invalid("comments", pulls::suggestion_codes::SUGGESTION_OUTDATED)
    );
}
