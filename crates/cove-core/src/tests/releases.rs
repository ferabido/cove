//! Releases (E15.2): the flow, permissions, drafts and events.

use super::repos::{Fixture, user};
use super::repos_access::collaborate;
use crate::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use crate::releases::{
    self, CreateRelease, DeleteRelease, Drafts, ListReleases, ReleaseSelector, UpdateRelease,
};
use crate::repos::{RepoRef, Role, Visibility};
use crate::{Actor, Error, PageRequest, RepoId};

pub(super) async fn seed_repo(f: &Fixture, actor: &Actor, repo: RepoId) {
    code_write::commit_files(
        f.ctx(),
        actor,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".into(),
            create_branch: false,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("a\n".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "Start".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
}

fn create(repo: RepoId, tag: &str, draft: bool) -> CreateRelease {
    CreateRelease {
        repo: RepoRef::Id(repo),
        tag_name: tag.into(),
        target: None,
        title: None,
        body: Some("notes".into()),
        draft,
        prerelease: false,
    }
}

fn kinds(f: &Fixture) -> Vec<&'static str> {
    f.take_events()
        .iter()
        .map(|e| e.event.kind())
        .filter(|k| k.starts_with("release."))
        .collect()
}

#[tokio::test]
async fn events_follow_publication_and_drafts_stay_silent() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    seed_repo(&f, &alice, repo.id).await;
    f.take_events();

    let draft = releases::create_release(f.ctx(), &alice, create(repo.id, "v1", true))
        .await
        .unwrap();
    assert!(draft.commit.is_none(), "a draft makes no tag");
    releases::upload_release_asset(
        f.ctx(),
        &alice,
        RepoRef::Id(repo.id),
        draft.id,
        "a.txt",
        None,
        b"x",
    )
    .await
    .unwrap();
    assert!(kinds(&f).is_empty());

    let publish = UpdateRelease {
        repo: RepoRef::Id(repo.id),
        release: draft.id,
        tag_name: None,
        target: None,
        title: Some("One".into()),
        body: None,
        draft: Some(false),
        prerelease: None,
    };
    let published = releases::update_release(f.ctx(), &alice, publish).await.unwrap();
    assert!(published.commit.is_some());
    assert!(published.latest);
    assert_eq!(kinds(&f), vec!["release.published"]);

    releases::delete_release(
        f.ctx(),
        &alice,
        DeleteRelease {
            repo: RepoRef::Id(repo.id),
            release: draft.id,
            delete_tag: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(kinds(&f), vec!["release.deleted"]);
    let none = releases::get_release(
        f.ctx(),
        &alice,
        RepoRef::Id(repo.id),
        ReleaseSelector::Tag("v1".into()),
    )
    .await;
    assert!(matches!(none, Err(Error::NotFound)));
}

#[tokio::test]
async fn only_writers_create_and_see_drafts() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    seed_repo(&f, &alice, repo.id).await;
    releases::create_release(f.ctx(), &alice, create(repo.id, "v1", true))
        .await
        .unwrap();
    releases::create_release(f.ctx(), &alice, create(repo.id, "v2", false))
        .await
        .unwrap();

    let list = |actor: &Actor, drafts| {
        let actor = actor.clone();
        let repo = repo.id;
        let f = &f;
        async move {
            releases::list_releases(
                f.ctx(),
                &actor,
                ListReleases {
                    repo: RepoRef::Id(repo),
                    drafts,
                    prerelease: None,
                    page: PageRequest::first(),
                },
            )
            .await
            .unwrap()
            .items
            .len()
        }
    };
    assert_eq!(list(&bob, Drafts::Include).await, 1);
    assert_eq!(list(&alice, Drafts::Include).await, 2);
    assert_eq!(list(&alice, Drafts::Hide).await, 1);
    assert_eq!(list(&alice, Drafts::Only).await, 1);
    assert_eq!(list(&bob, Drafts::Only).await, 0);

    assert!(
        releases::create_release(f.ctx(), &bob, create(repo.id, "v3", false))
            .await
            .is_err()
    );
    collaborate(&f, repo.id, f.bob, Role::Write).await;
    releases::create_release(f.ctx(), &bob, create(repo.id, "v3", false))
        .await
        .unwrap();
    let dup = releases::create_release(f.ctx(), &alice, create(repo.id, "v3", false)).await;
    assert!(matches!(dup, Err(Error::Conflict { .. })), "{dup:?}");
}
