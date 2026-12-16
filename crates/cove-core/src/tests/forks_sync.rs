//! Fork maintenance (E05.16): the parent goes away, sync from the parent.

use super::forks::{World, commit_to, put};
use super::repos::user;
use crate::Error;
use crate::repos::{
    self, ChangeVisibility, ForkRepository, RepoRef, SyncFork, SyncState, Visibility, fork_codes,
};

// ---------------------------------------------------------------------------------------------------
// E05.16: maintenance

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forks_survive_the_deletion_privatizing_and_a_gc_of_the_parent_and_the_last_member_takes_the_pool() {
    let w = World::new().await;
    let fork = w.bobs_fork().await;
    let second = repos::fork_repository(
        w.ctx(),
        &user(w.f.admin, false),
        ForkRepository {
            repo: RepoRef::Id(fork.id),
            owner: None,
            name: None,
        },
    )
    .await
    .unwrap();
    // Privatizing the parent changes nothing for the forks.
    let preview = repos::preview_visibility_change(w.ctx(), &w.alice, w.repo.clone(), Visibility::Private)
        .await
        .unwrap();
    repos::change_visibility(
        w.ctx(),
        &w.alice,
        ChangeVisibility {
            repo: w.repo.clone(),
            visibility: Visibility::Private,
            confirm: preview.confirm,
        },
    )
    .await
    .unwrap();
    let bob = w.bob();
    let still = repos::get_repository(w.ctx(), &bob, RepoRef::Id(fork.id))
        .await
        .unwrap();
    assert_eq!(still.visibility, Visibility::Public);
    assert_eq!(
        w.tip_in(fork.id, "refs/heads/main").await.as_deref(),
        Some(w.main.as_str())
    );

    // Deleting the parent (and emptying the trash) loses nothing: the forks read from the pool.
    repos::delete_repository(w.ctx(), &w.alice, w.repo.clone())
        .await
        .unwrap();
    std::fs::remove_dir_all(w.f.storage().trash_dir()).unwrap();
    assert_eq!(
        w.tip_in(second.id, "refs/heads/main").await.as_deref(),
        Some(w.main.as_str())
    );
    let info = repos::get_fork_info(w.ctx(), &bob, RepoRef::Id(fork.id))
        .await
        .unwrap();
    assert!(info.is_fork);
    assert!(info.parent.is_none());
    // The fork is a normal repository: it can be pushed to and forked again.
    let work = commit_to(
        w.ctx(),
        &bob,
        &RepoRef::Id(fork.id),
        "main",
        None,
        vec![put("n.txt", "n\n")],
        "News",
    )
    .await;
    assert_eq!(
        w.tip_in(fork.id, "refs/heads/main").await.as_deref(),
        Some(work.as_str())
    );
    assert_eq!(w.pools().len(), 1);

    // The last member takes the pool with it.
    repos::delete_repository(w.ctx(), &bob, RepoRef::Id(fork.id))
        .await
        .unwrap();
    assert_eq!(w.pools().len(), 1, "a member is left");
    repos::delete_repository(w.ctx(), &user(w.f.admin, false), RepoRef::Id(second.id))
        .await
        .unwrap();
    assert!(w.pools().is_empty(), "{:?}", w.pools());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sync_fork_fast_forwards_and_reports_divergence() {
    let w = World::new().await;
    let fork = w.bobs_fork().await;
    let bob = w.bob();
    let sync = |branch: Option<&str>| {
        let (ctx, bob, id) = (w.ctx(), bob.clone(), fork.id);
        let branch = branch.map(str::to_owned);
        async move {
            repos::sync_fork(
                ctx,
                &bob,
                SyncFork {
                    repo: RepoRef::Id(id),
                    branch,
                },
            )
            .await
        }
    };
    // Nothing new.
    let done = sync(None).await.unwrap();
    assert_eq!(done.state, SyncState::UpToDate);
    assert_eq!(done.tip, w.main);

    // The parent moves on: a fast-forward, and the objects arrive.
    let news = w.push("main", "news.txt", "news\n", "News").await;
    let done = sync(None).await.unwrap();
    assert_eq!(done.state, SyncState::FastForwarded);
    assert_eq!(done.previous.as_deref(), Some(w.main.as_str()));
    assert_eq!(done.tip, news);
    assert_eq!(done.commits, 1);
    assert_eq!(
        w.tip_in(fork.id, "refs/heads/main").await.as_deref(),
        Some(news.as_str())
    );
    let files = crate::code::get_commit(
        w.ctx(),
        &bob,
        crate::code::GetCommit {
            repo: RepoRef::Id(fork.id),
            rev: Some(news.clone()),
            containing: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(files.commit.id, news);

    // Both sides move: diverged, nothing changes.
    w.push("main", "theirs.txt", "t\n", "Theirs").await;
    let mine = commit_to(
        w.ctx(),
        &bob,
        &RepoRef::Id(fork.id),
        "main",
        None,
        vec![put("mine.txt", "m\n")],
        "Mine",
    )
    .await;
    let done = sync(None).await.unwrap();
    assert_eq!(done.state, SyncState::Diverged);
    assert_eq!((done.ahead, done.behind), (1, 1));
    assert_eq!(done.tip, mine);
    assert_eq!(
        w.tip_in(fork.id, "refs/heads/main").await.as_deref(),
        Some(mine.as_str())
    );

    // A branch the fork lacks is created; one the parent lacks is unknown.
    w.branch("topic", "t.txt", "t\n", "Topic").await;
    assert_eq!(sync(Some("topic")).await.unwrap().state, SyncState::FastForwarded);
    assert_eq!(
        sync(Some("nope")).await.unwrap_err(),
        Error::invalid("branch", crate::codes::UNKNOWN)
    );

    // Others may not sync it, and a repository that is no fork cannot.
    assert_eq!(
        repos::sync_fork(
            w.ctx(),
            &w.alice,
            SyncFork {
                repo: RepoRef::Id(fork.id),
                branch: None
            }
        )
        .await
        .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        repos::sync_fork(
            w.ctx(),
            &w.alice,
            SyncFork {
                repo: w.repo.clone(),
                branch: None
            }
        )
        .await
        .unwrap_err(),
        Error::conflict(fork_codes::NOT_A_FORK)
    );
    // The parent is deleted: nothing to sync from.
    repos::delete_repository(w.ctx(), &w.alice, w.repo.clone())
        .await
        .unwrap();
    assert_eq!(
        sync(None).await.unwrap_err(),
        Error::conflict(fork_codes::PARENT_GONE)
    );
}
