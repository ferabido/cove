//! Revert and cherry-pick (E11.31): a commit or a merged pull request becomes a branch and a pull request.

use super::pulls::World;
use crate::Error;
use crate::code::{self, ReadFile};
use crate::code_write::codes as write_codes;
use crate::issues::IssueRef;
use crate::pulls::{
    self, MergeOutcome, MergePullRequest, MergeStyle, PickCommit, PickKind, PickOutcome, RevertPullRequest,
};
use crate::repos::RepoRef;

async fn file(w: &World, rev: &str, path: &str) -> Option<String> {
    code::read_file(
        w.ctx(),
        &w.alice,
        ReadFile {
            repo: RepoRef::name("alice", "demo"),
            rev: Some(rev.to_owned()),
            path: path.to_owned(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .ok()
    .and_then(|f| f.text)
}

fn pick(commit: &str, kind: PickKind) -> PickCommit {
    PickCommit {
        repo: RepoRef::name("alice", "demo"),
        commit: commit.to_owned(),
        kind,
        onto: None,
        new_branch: None,
        mainline: None,
        open_pull_request: true,
        title: None,
        body: None,
    }
}

fn picked(outcome: PickOutcome) -> pulls::PickedBranch {
    match outcome {
        PickOutcome::Picked(done) => *done,
        other => panic!("not picked: {other:?}"),
    }
}

async fn merge(w: &World, number: i64, style: MergeStyle) {
    w.check(number).await;
    let outcome = pulls::merge_pull_request(
        w.ctx(),
        &w.alice,
        MergePullRequest {
            pull: IssueRef::new(w.repo.clone(), number),
            style: Some(style),
            title: None,
            message: None,
            delete_branch: false,
            expected_head: None,
            expected_base: None,
            override_protection: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(outcome, MergeOutcome::Merged(_)));
}

#[tokio::test]
async fn a_commit_is_cherry_picked_onto_a_branch_with_a_pull_request() {
    let w = World::new().await;
    let side = w.branch("side", "b.txt", "b\n", "Add b").await;
    let done = picked(
        pulls::pick_commit(w.ctx(), &w.alice, pick(&side, PickKind::CherryPick))
            .await
            .unwrap(),
    );
    assert_eq!(done.onto, "main");
    assert!(done.branch.starts_with("cherry-pick-"), "{}", done.branch);
    assert_eq!(file(&w, &done.branch, "b.txt").await.as_deref(), Some("b\n"));
    assert_eq!(file(&w, "main", "b.txt").await, None, "main did not move");
    let pull = done.pull_request.expect("a pull request");
    assert_eq!(pull.base_branch, "main");
    assert_eq!(pull.head_branch, done.branch);
    assert_eq!(pull.issue.title, "Add b");

    // The same pick again gets the next free name; a name given and taken is refused.
    let again = picked(
        pulls::pick_commit(w.ctx(), &w.alice, pick(&side, PickKind::CherryPick))
            .await
            .unwrap(),
    );
    assert_eq!(again.branch, format!("{}-2", done.branch));
    let mut named = pick(&side, PickKind::CherryPick);
    named.new_branch = Some(done.branch.clone());
    assert_eq!(
        pulls::pick_commit(w.ctx(), &w.alice, named).await.unwrap_err(),
        Error::conflict(write_codes::BRANCH_EXISTS)
    );

    // Without a pull request, onto another branch.
    w.branch("release", "r.txt", "r\n", "Release").await;
    let mut bare = pick(&side, PickKind::CherryPick);
    bare.onto = Some("release".into());
    bare.open_pull_request = false;
    bare.new_branch = Some("backport".into());
    let backport = picked(pulls::pick_commit(w.ctx(), &w.alice, bare).await.unwrap());
    assert!(backport.pull_request.is_none());
    assert_eq!(file(&w, "backport", "b.txt").await.as_deref(), Some("b\n"));
    assert_eq!(file(&w, "backport", "r.txt").await.as_deref(), Some("r\n"));
}

#[tokio::test]
async fn a_conflicting_pick_makes_nothing_and_names_the_files() {
    let w = World::new().await;
    let side = w.branch("side", "a.txt", "one\nTWO\nthree\n", "Change two").await;
    w.push("main", "a.txt", "one\nzwei\nthree\n", "Change two differently")
        .await;
    let outcome = pulls::pick_commit(w.ctx(), &w.alice, pick(&side, PickKind::CherryPick))
        .await
        .unwrap();
    match outcome {
        PickOutcome::Conflicts { files, total } => {
            assert_eq!(files, vec!["a.txt".to_owned()]);
            assert_eq!(total, 1);
        }
        other => panic!("{other:?}"),
    }
    let branches = code::list_branches(
        w.ctx(),
        &w.alice,
        code::ListBranches {
            repo: RepoRef::name("alice", "demo"),
            query: None,
            divergence: false,
            page: crate::PageRequest::first(),
        },
    )
    .await
    .unwrap();
    assert_eq!(branches.items.len(), 2, "main and side only");
}

#[tokio::test]
async fn a_merged_pull_request_is_reverted_whatever_its_merge_style() {
    for style in [MergeStyle::Merge, MergeStyle::Squash, MergeStyle::Rebase] {
        let w = World::new().await;
        w.branch("feature", "b.txt", "b\n", "Add b").await;
        let number = w.open("feature").await.issue.number;
        // Not merged yet.
        assert_eq!(
            pulls::revert_pull_request(
                w.ctx(),
                &w.alice,
                RevertPullRequest {
                    pull: IssueRef::new(w.repo.clone(), number),
                    onto: None,
                    new_branch: None,
                },
            )
            .await
            .unwrap_err(),
            Error::conflict(pulls::codes::NOT_MERGED)
        );
        merge(&w, number, style).await;
        assert_eq!(file(&w, "main", "b.txt").await.as_deref(), Some("b\n"));
        let done = picked(
            pulls::revert_pull_request(
                w.ctx(),
                &w.alice,
                RevertPullRequest {
                    pull: IssueRef::new(w.repo.clone(), number),
                    onto: None,
                    new_branch: None,
                },
            )
            .await
            .unwrap(),
        );
        assert!(done.branch.starts_with("revert-"), "{style:?} {}", done.branch);
        assert_eq!(file(&w, &done.branch, "b.txt").await, None, "{style:?}");
        assert_eq!(
            file(&w, &done.branch, "a.txt").await.as_deref(),
            Some("one\ntwo\nthree\n")
        );
        let pull = done.pull_request.unwrap();
        assert_eq!(pull.issue.title, format!("Revert \"{}\"", "Add b"));
        assert!(
            pull.issue.body.contains(&format!("#{number}")),
            "{}",
            pull.issue.body
        );
    }
}

#[tokio::test]
async fn reverting_what_is_not_in_the_branch_is_refused() {
    let w = World::new().await;
    let side = w.branch("side", "b.txt", "b\n", "Add b").await;
    // main never had b.txt: reverting the commit changes nothing there.
    assert_eq!(
        pulls::pick_commit(w.ctx(), &w.alice, pick(&side, PickKind::Revert))
            .await
            .unwrap_err(),
        Error::conflict(write_codes::NOTHING_TO_COMMIT)
    );
    // A mainline on a plain commit is invalid.
    let mut bad = pick(&side, PickKind::CherryPick);
    bad.mainline = Some(1);
    assert!(matches!(
        pulls::pick_commit(w.ctx(), &w.alice, bad).await.unwrap_err(),
        Error::Invalid { .. }
    ));
    let mut unknown = pick("nonexistent", PickKind::CherryPick);
    unknown.new_branch = None;
    assert!(matches!(
        pulls::pick_commit(w.ctx(), &w.alice, unknown).await.unwrap_err(),
        Error::Invalid { .. }
    ));
}
