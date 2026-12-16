//! Viewed marks (E11.26) and the recently pushed branches (E11.22).

use super::pulls::World;
use super::repos::user;
use crate::issues::IssueRef;
use crate::pulls::{self, SetFileViewed};
use crate::{Error, codes};

#[tokio::test]
async fn a_viewed_mark_remembers_the_blob_and_goes_stale_when_the_file_changes() {
    let w = World::new().await;
    w.branch("feature", "a.txt", "one\ntwo\nthree\nfour\n", "Extend a")
        .await;
    let pull = w.open("feature").await;
    let reference = IssueRef::new(w.repo.clone(), pull.issue.number);
    let set = |viewed: bool, path: &str| SetFileViewed {
        pull: reference.clone(),
        path: path.into(),
        viewed,
    };
    pulls::set_file_viewed(w.ctx(), &w.alice, set(true, "a.txt"))
        .await
        .unwrap();
    let marks = pulls::list_viewed_files(w.ctx(), &w.alice, reference.clone())
        .await
        .unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].path, "a.txt");
    let first = marks[0].blob_id.clone();
    assert_eq!(first.len(), 40);
    // The marks are private to the user.
    let bob = user(w.f.bob, false);
    assert!(
        pulls::list_viewed_files(w.ctx(), &bob, reference.clone())
            .await
            .unwrap()
            .is_empty()
    );
    // A push that changes the file leaves the old mark behind with the old blob; ticking again replaces it.
    w.push("feature", "a.txt", "one\ntwo\nthree\nfour\nfive\n", "More")
        .await;
    let marks = pulls::list_viewed_files(w.ctx(), &w.alice, reference.clone())
        .await
        .unwrap();
    assert_eq!(marks[0].blob_id, first, "nothing rewrites the mark");
    pulls::set_file_viewed(w.ctx(), &w.alice, set(true, "a.txt"))
        .await
        .unwrap();
    let marks = pulls::list_viewed_files(w.ctx(), &w.alice, reference.clone())
        .await
        .unwrap();
    assert_ne!(marks[0].blob_id, first);
    // A file the pull request does not change cannot be ticked; unticking removes the mark.
    let refused = pulls::set_file_viewed(w.ctx(), &w.alice, set(true, "README.md")).await;
    assert!(matches!(refused, Err(Error::Invalid { .. })));
    pulls::set_file_viewed(w.ctx(), &w.alice, set(false, "a.txt"))
        .await
        .unwrap();
    assert!(
        pulls::list_viewed_files(w.ctx(), &w.alice, reference)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn anonymous_actors_keep_no_marks() {
    let w = World::new().await;
    w.branch("feature", "a.txt", "x\n", "Change").await;
    let pull = w.open("feature").await;
    let reference = IssueRef::new(w.repo.clone(), pull.issue.number);
    let anonymous = crate::Actor::Anonymous;
    let result = pulls::set_file_viewed(
        w.ctx(),
        &anonymous,
        SetFileViewed {
            pull: reference.clone(),
            path: "a.txt".into(),
            viewed: true,
        },
    )
    .await;
    assert!(matches!(result, Err(Error::Unauthenticated)), "{result:?}");
    assert!(
        pulls::list_viewed_files(w.ctx(), &anonymous, reference)
            .await
            .unwrap()
            .is_empty()
    );
    let empty = pulls::set_file_viewed(
        w.ctx(),
        &w.alice,
        SetFileViewed {
            pull: IssueRef::new(w.repo.clone(), pull.issue.number),
            path: String::new(),
            viewed: true,
        },
    )
    .await;
    assert!(matches!(empty, Err(Error::Invalid { ref fields }) if fields[0].code == codes::REQUIRED));
}

#[tokio::test]
async fn recent_branches_are_the_pushes_of_the_actor_without_a_pull_request() {
    let w = World::new().await;
    w.branch("feature", "a.txt", "x\n", "Change").await;
    w.branch("other", "b.txt", "y\n", "Other").await;
    let mut names: Vec<String> = pulls::list_recent_branches(w.ctx(), &w.alice, w.repo.clone())
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.name)
        .collect();
    names.sort();
    assert_eq!(names, ["feature", "other"], "the default branch is left out");
    // Somebody else pushed nothing; anonymous actors get nothing.
    let bob = user(w.f.bob, false);
    assert!(
        pulls::list_recent_branches(w.ctx(), &bob, w.repo.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        pulls::list_recent_branches(w.ctx(), &crate::Actor::Anonymous, w.repo.clone())
            .await
            .unwrap()
            .is_empty()
    );
    // A branch with an open pull request is no longer suggested.
    w.open("feature").await;
    let names: Vec<String> = pulls::list_recent_branches(w.ctx(), &w.alice, w.repo.clone())
        .await
        .unwrap()
        .into_iter()
        .map(|b| b.name)
        .collect();
    assert_eq!(names, ["other"]);
}
