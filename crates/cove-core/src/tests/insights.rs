//! Repository insights (E17.8) on a fixture history: two authors, a merge, line counts per week.

use super::repos::{Fixture, user};
use crate::Actor;
use crate::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use crate::insights::{self, Computed, InsightsState};
use crate::repos::{RepoRef, Visibility};
use cove_store::ids::RepoId;

async fn commit(f: &Fixture, who: &Actor, repo: RepoId, branch: &str, create: bool, file: &str, text: &str) {
    let done = code_write::commit_files(
        f.ctx(),
        who,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: branch.to_owned(),
            create_branch: create,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: file.into(),
                content: FileData::Text(text.to_owned()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: format!("change {file}"),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(done, CommitOutcome::Committed(_)));
}

#[tokio::test]
async fn contributors_weeks_and_the_graph_come_from_the_history() {
    let f = Fixture::new().await;
    let (alice, admin) = (user(f.alice, false), user(f.admin, true));
    let repo = f.create(f.alice, "demo", Visibility::Public).await.id;

    // Nothing yet.
    let empty = insights::get_repository_insights(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!((empty.state, empty.insights), (InsightsState::Empty, None));

    commit(&f, &alice, repo, "main", true, "a.txt", "one\ntwo\nthree\n").await;
    commit(
        &f,
        &alice,
        repo,
        "main",
        false,
        "a.txt",
        "one\ntwo\nthree\nfour\n",
    )
    .await;
    commit(&f, &admin, repo, "main", false, "b.txt", "x\ny\n").await;

    // The first read queues the job and has nothing to show.
    let pending = insights::get_repository_insights(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!((pending.state, pending.insights), (InsightsState::Pending, None));
    assert_eq!(insights::compute(f.ctx(), repo).await.unwrap(), Computed::Stored);
    assert_eq!(insights::compute(f.ctx(), repo).await.unwrap(), Computed::Current);

    let view = insights::get_repository_insights(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!(view.state, InsightsState::Current);
    let data = view.insights.unwrap();
    assert_eq!((data.commits, data.truncated, data.diff_commits), (3, false, 3));
    assert_eq!(data.contributors.len(), 2);
    assert_eq!(data.contributors[0].commits, 2, "the busiest first");
    assert_eq!(
        (data.contributors[0].insertions, data.contributors[0].deletions),
        (4, 0)
    );
    assert_eq!(
        (data.contributors[1].commits, data.contributors[1].insertions),
        (1, 2)
    );
    let (commits, added): (u64, u64) = data
        .weeks
        .iter()
        .fold((0, 0), |(c, i), w| (c + w.commits, i + w.insertions));
    assert_eq!((commits, added), (3, 6));
    assert!(
        data.weeks
            .windows(2)
            .all(|w| w[1].start - w[0].start == 7 * 24 * 3600)
    );
    // Newest commit first; a straight history stays in lane 0.
    assert_eq!(data.graph.len(), 3);
    assert_eq!(data.graph[0].summary, "change b.txt");
    assert!(data.graph.iter().all(|g| g.lane == 0));
    assert_eq!(data.graph[0].parents, [data.graph[1].id.clone()]);

    // A new commit makes the stored numbers stale until the job ran again.
    commit(&f, &alice, repo, "main", false, "c.txt", "z\n").await;
    let stale = insights::get_repository_insights(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!(stale.state, InsightsState::Stale);
    assert_eq!(stale.insights.unwrap().commits, 3);
    insights::run_job(f.ctx(), &format!("{{\"repo\": {}}}", repo.get()))
        .await
        .unwrap();
    let fresh = insights::get_repository_insights(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo))
        .await
        .unwrap();
    assert_eq!(
        (fresh.state, fresh.insights.unwrap().commits),
        (InsightsState::Current, 4)
    );
}

#[tokio::test]
async fn insights_follow_the_read_permission_and_a_missing_repository_is_success() {
    let f = Fixture::new().await;
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "secret", Visibility::Private).await.id;
    assert!(matches!(
        insights::get_repository_insights(f.ctx(), &bob, RepoRef::Id(repo)).await,
        Err(crate::Error::NotFound)
    ));
    assert!(
        insights::get_repository_insights(f.ctx(), &Actor::Anonymous, RepoRef::Id(repo))
            .await
            .is_err()
    );
    assert_eq!(
        insights::compute(f.ctx(), RepoId::new(99_999)).await.unwrap(),
        Computed::Gone
    );
    insights::run_job(f.ctx(), "{\"repo\": 99999}").await.unwrap();
    assert!(!insights::run_job(f.ctx(), "{").await.unwrap_err().retryable);
}
