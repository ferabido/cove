//! Forks and pull requests across forks (E05.15, E05.16, E11.14, E11.15).

use cove_git::{Deadline, repo_path};

pub(super) use super::pulls::{World, commit_to, put};
use super::repos::user;
use super::repos_access::collaborate;
use crate::actor::Actor;
use crate::repos::{
    self, ChangeVisibility, ForkRepository, RepoRef, Repository, Role, Visibility, fork_codes,
};
use crate::{Error, PageRequest};

fn deadline() -> Deadline {
    Deadline::after(std::time::Duration::from_secs(30))
}

impl World {
    pub(super) fn bob(&self) -> Actor {
        user(self.f.bob, false)
    }

    pub(super) async fn fork_as(&self, actor: &Actor, repo: RepoRef) -> Result<Repository, Error> {
        repos::fork_repository(
            self.ctx(),
            actor,
            ForkRepository {
                repo,
                owner: None,
                name: None,
            },
        )
        .await
    }

    /// bob's fork of alice/demo.
    pub(super) async fn bobs_fork(&self) -> Repository {
        self.fork_as(&self.bob(), self.repo.clone()).await.unwrap()
    }

    pub(super) async fn tip_in(&self, repo: crate::RepoId, reference: &str) -> Option<String> {
        self.ctx()
            .repos()
            .resolve_revision(repo.get(), reference, deadline())
            .await
            .ok()
            .map(|r| r.commit.to_hex())
    }

    pub(super) fn pools(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.f.storage().pools_dir())
            .map(|d| {
                d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

fn objects_dir(w: &World, repo: crate::RepoId) -> std::path::PathBuf {
    repo_path(w.f.storage().repos_dir(), repo.get()).join("objects")
}

fn dir_size(path: &std::path::Path) -> u64 {
    std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let meta = e.metadata().unwrap();
            if meta.is_dir() {
                dir_size(&e.path())
            } else {
                meta.len()
            }
        })
        .sum()
}

// ---------------------------------------------------------------------------------------------------
// E05.15: the fork model

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fork_has_the_branches_of_the_parent_and_borrows_its_objects_from_the_pool() {
    let w = World::new().await;
    // Something sizeable in the parent.
    let mut x = 88172645463325252u64;
    let big: String = (0..300_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            char::from(b'a' + u8::try_from(x % 26).unwrap())
        })
        .collect();
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "main",
        None,
        vec![put("big.txt", &big)],
        "Big",
    )
    .await;
    w.branch("topic", "t.txt", "t\n", "Topic").await;
    let main = w.tip_in(w.repo_id, "refs/heads/main").await.unwrap();
    w.f.take_events();

    let fork = w.bobs_fork().await;
    assert!(fork.is_fork);
    assert_eq!(fork.full_name, "bob/demo");
    assert_eq!(fork.visibility, Visibility::Public);
    assert_eq!(fork.default_branch, "main");
    assert!(!fork.empty);
    assert_eq!(
        w.tip_in(fork.id, "refs/heads/main").await.as_deref(),
        Some(main.as_str())
    );
    assert!(w.tip_in(fork.id, "refs/heads/topic").await.is_some());

    // One pool; the fork stores next to nothing of its own.
    assert_eq!(w.pools().len(), 1, "{:?}", w.pools());
    let alternates = objects_dir(&w, fork.id).join("info/alternates");
    assert!(std::fs::read_to_string(alternates).unwrap().contains("pools"));
    assert!(dir_size(&objects_dir(&w, fork.id)) < 30_000);
    assert!(dir_size(&w.f.storage().pools_dir()) > 250_000);

    let kinds: Vec<&str> = w.f.take_events().iter().map(|e| e.event.kind()).collect();
    assert!(
        kinds.contains(&"repository.created") && kinds.contains(&"repository.forked"),
        "{kinds:?}"
    );

    let info = repos::get_fork_info(w.ctx(), &w.alice, RepoRef::Id(fork.id))
        .await
        .unwrap();
    assert!(info.is_fork);
    assert_eq!(info.parent.unwrap().id, w.repo_id);
    let parent_info = repos::get_fork_info(w.ctx(), &w.alice, w.repo.clone())
        .await
        .unwrap();
    assert!(!parent_info.is_fork);
    assert_eq!(parent_info.fork_count, 1);

    // A second fork (by an admin into another name) joins the same network and the same pool.
    let carol = user(w.f.admin, false);
    let second = repos::fork_repository(
        w.ctx(),
        &carol,
        ForkRepository {
            repo: RepoRef::Id(fork.id),
            owner: None,
            name: Some("demo-two".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(w.pools().len(), 1);
    assert!(dir_size(&objects_dir(&w, second.id)) < 30_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forking_follows_the_rules() {
    let w = World::new().await;
    let bob = w.bob();
    // Not signed in.
    assert!(matches!(
        w.fork_as(&Actor::Anonymous, w.repo.clone()).await,
        Err(Error::Unauthenticated)
    ));
    // Your own repository, or the owner of the parent.
    assert_eq!(
        w.fork_as(&w.alice, w.repo.clone()).await.unwrap_err(),
        Error::conflict(fork_codes::OWN_REPOSITORY)
    );
    let fork = w.bobs_fork().await;
    // Once per owner.
    assert_eq!(
        w.fork_as(&bob, w.repo.clone()).await.unwrap_err(),
        Error::conflict(fork_codes::FORK_EXISTS)
    );
    // A name that is taken.
    let taken = repos::fork_repository(
        w.ctx(),
        &user(w.f.admin, false),
        ForkRepository {
            repo: w.repo.clone(),
            owner: None,
            name: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(taken.full_name, "root/demo");
    // A bad name.
    assert!(matches!(
        repos::fork_repository(
            w.ctx(),
            &bob,
            ForkRepository {
                repo: RepoRef::Id(fork.id),
                owner: None,
                name: Some("a b".into()),
            }
        )
        .await,
        Err(Error::Invalid { .. })
    ));
    // A private repository is not found for those who may not read it, and is private when forked.
    let secret = w.f.create(w.f.alice, "secret", Visibility::Private).await;
    commit_to(
        w.ctx(),
        &w.alice,
        &RepoRef::Id(secret.id),
        "main",
        None,
        vec![put("s", "s\n")],
        "S",
    )
    .await;
    assert_eq!(
        w.fork_as(&bob, RepoRef::Id(secret.id)).await.unwrap_err(),
        Error::NotFound
    );
    collaborate(&w.f, secret.id, w.f.bob, Role::Read).await;
    let private_fork = w.fork_as(&bob, RepoRef::Id(secret.id)).await.unwrap();
    assert_eq!(private_fork.visibility, Visibility::Private);
    // An empty repository cannot be forked.
    let empty = w.f.create(w.f.alice, "empty", Visibility::Public).await;
    assert_eq!(
        w.fork_as(&bob, RepoRef::Id(empty.id)).await.unwrap_err(),
        Error::conflict(fork_codes::EMPTY_REPOSITORY)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_list_of_forks_shows_what_the_actor_may_see() {
    let w = World::new().await;
    let public = w.bobs_fork().await;
    // A private fork of the public repository: bob makes his fork private.
    let admin_fork = repos::fork_repository(
        w.ctx(),
        &user(w.f.admin, false),
        ForkRepository {
            repo: w.repo.clone(),
            owner: None,
            name: None,
        },
    )
    .await
    .unwrap();
    let preview = repos::preview_visibility_change(
        w.ctx(),
        &user(w.f.admin, false),
        RepoRef::Id(admin_fork.id),
        Visibility::Private,
    )
    .await
    .unwrap();
    repos::change_visibility(
        w.ctx(),
        &user(w.f.admin, false),
        ChangeVisibility {
            repo: RepoRef::Id(admin_fork.id),
            visibility: Visibility::Private,
            confirm: preview.confirm,
        },
    )
    .await
    .unwrap();

    let names =
        |page: crate::Page<Repository>| page.items.into_iter().map(|r| r.full_name).collect::<Vec<_>>();
    let alice = names(
        repos::list_forks(w.ctx(), &w.alice, w.repo.clone(), PageRequest::first())
            .await
            .unwrap(),
    );
    assert_eq!(alice, vec!["bob/demo".to_owned()], "{alice:?}");
    let owner_of_private = names(
        repos::list_forks(
            w.ctx(),
            &user(w.f.admin, false),
            w.repo.clone(),
            PageRequest::first(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(owner_of_private.len(), 2);
    let anonymous = names(
        repos::list_forks(w.ctx(), &Actor::Anonymous, w.repo.clone(), PageRequest::first())
            .await
            .unwrap(),
    );
    assert_eq!(anonymous, vec!["bob/demo".to_owned()]);
    let _ = public;
    // Pages are bounded.
    let first = repos::list_forks(
        w.ctx(),
        &user(w.f.admin, false),
        w.repo.clone(),
        PageRequest::first().with_limit(1),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 1);
    assert!(first.next_cursor.is_some());
}
