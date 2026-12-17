//! The wiki of a repository (E17.1): storage, pages, permissions, events and git access.

use super::repos::{Fixture, user};
use super::repos_access::collaborate;
use crate::git_auth::{self, GitNeed};
use crate::repos::{self, RepoRef, Role, UpdateRepositoryFeatures, Visibility};
use crate::wiki::{
    self, DeletePage, GetPage, ListPages, RenamePage, UploadAsset, WriteMode, WritePage, codes,
};
use crate::{Actor, Error, PageRequest, RepoId};

fn write(repo: RepoId, name: &str, content: &str) -> WritePage {
    WritePage {
        repo: RepoRef::Id(repo),
        name: name.into(),
        content: content.into(),
        message: None,
        expected_sha: None,
        mode: WriteMode::Upsert,
    }
}

fn get(repo: RepoId, name: &str) -> GetPage {
    GetPage {
        repo: RepoRef::Id(repo),
        name: name.into(),
        revision: None,
    }
}

async fn names(f: &Fixture, actor: &Actor, repo: RepoId) -> Vec<String> {
    wiki::list_pages(
        f.ctx(),
        actor,
        ListPages {
            repo: RepoRef::Id(repo),
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap()
    .pages
    .items
    .into_iter()
    .map(|p| p.name)
    .collect()
}

fn kinds(f: &Fixture) -> Vec<&'static str> {
    f.take_events()
        .iter()
        .map(|e| e.event.kind())
        .filter(|k| k.starts_with("wiki."))
        .collect()
}

#[tokio::test]
async fn a_wiki_without_pages_is_empty_and_the_first_write_makes_the_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    assert!(!f.storage().exists(cove_git::wiki_key(repo.id.get())));
    assert!(names(&f, &alice, repo.id).await.is_empty());
    assert_eq!(
        wiki::get_page(f.ctx(), &alice, get(repo.id, "Home")).await,
        Err(Error::NotFound)
    );
    assert!(
        !f.storage().exists(cove_git::wiki_key(repo.id.get())),
        "reading creates nothing"
    );

    let done = wiki::write_page(f.ctx(), &alice, write(repo.id, "Home", "# Welcome\n"))
        .await
        .unwrap();
    assert!(done.commit.is_some());
    assert_eq!(done.page.content, "# Welcome\n");
    assert_eq!(done.page.title, "Home");
    assert!(f.storage().exists(cove_git::wiki_key(repo.id.get())));
    assert_eq!(kinds(&f), vec!["wiki.changed"]);
    // The code repository has no trace of it.
    assert!(f.storage().exists(repo.id.get()));
}

#[tokio::test]
async fn pages_are_listed_by_name_with_folders_and_layout_pages_left_out() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    for (name, text) in [
        ("Home", "home"),
        ("guide/Install notes", "install"),
        ("zebra", "z"),
        ("Apple", "a"),
        ("_Sidebar", "side"),
        ("_Footer", "foot"),
    ] {
        wiki::write_page(f.ctx(), &alice, write(repo.id, name, text))
            .await
            .unwrap();
    }
    assert_eq!(
        names(&f, &alice, repo.id).await,
        ["Apple", "guide/Install-notes", "Home", "zebra"]
    );
    let page = wiki::get_page(f.ctx(), &alice, get(repo.id, "guide/Install notes"))
        .await
        .unwrap();
    assert_eq!(page.name, "guide/Install-notes");
    assert_eq!(page.title, "Install notes");
    assert_eq!(page.path, "guide/Install-notes.md");
    assert_eq!(
        page.last_revision.as_ref().unwrap().summary,
        "Add page 'guide/Install notes'"
    );
    let layout = wiki::get_layout(f.ctx(), &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert_eq!(layout.sidebar.unwrap().content, "side");
    assert_eq!(layout.footer.unwrap().content, "foot");
    assert!(layout.can_write);

    // Paging: two at a time, stable cursor.
    let first = wiki::list_pages(
        f.ctx(),
        &alice,
        ListPages {
            repo: RepoRef::Id(repo.id),
            page: PageRequest::first().with_limit(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(first.pages.items.len(), 2);
    let second = wiki::list_pages(
        f.ctx(),
        &alice,
        ListPages {
            repo: RepoRef::Id(repo.id),
            page: PageRequest::after(first.pages.next_cursor.clone().unwrap()).with_limit(2),
        },
    )
    .await
    .unwrap();
    let rest: Vec<_> = second.pages.items.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(rest, ["Home", "zebra"]);
    assert!(second.pages.next_cursor.is_none());
}

#[tokio::test]
async fn bad_names_and_texts_are_refused() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    for bad in ["", "../x", "_new", "a:b", ".hidden"] {
        let result = wiki::write_page(f.ctx(), &alice, write(repo.id, bad, "x")).await;
        assert!(
            matches!(result, Err(Error::Invalid { .. })),
            "{bad:?}: {result:?}"
        );
    }
    let big = "x".repeat(wiki::MAX_PAGE_BYTES + 1);
    assert!(matches!(
        wiki::write_page(f.ctx(), &alice, write(repo.id, "Big", &big)).await,
        Err(Error::Invalid { .. })
    ));
    let mut input = write(repo.id, "Msg", "x");
    input.message = Some("m".repeat(wiki::MAX_MESSAGE_BYTES + 1));
    assert!(matches!(
        wiki::write_page(f.ctx(), &alice, input).await,
        Err(Error::Invalid { .. })
    ));
    assert!(matches!(
        wiki::get_page(f.ctx(), &alice, get(repo.id, "a/../b")).await,
        Err(Error::Invalid { .. })
    ));
    let mut input = get(repo.id, "Home");
    input.revision = Some("main".into());
    assert!(matches!(
        wiki::get_page(f.ctx(), &alice, input).await,
        Err(Error::Invalid { .. })
    ));
}

#[tokio::test]
async fn writes_are_checked_against_concurrent_changes() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let first = wiki::write_page(f.ctx(), &alice, write(repo.id, "Page", "one\n"))
        .await
        .unwrap();
    // Create refuses an existing page; update refuses a missing one.
    let mut again = write(repo.id, "Page", "two\n");
    again.mode = WriteMode::Create;
    assert_eq!(
        wiki::write_page(f.ctx(), &alice, again).await.unwrap_err(),
        Error::conflict(codes::PAGE_EXISTS)
    );
    let mut missing = write(repo.id, "Missing", "x");
    missing.mode = WriteMode::Update;
    assert_eq!(
        wiki::write_page(f.ctx(), &alice, missing).await.unwrap_err(),
        Error::NotFound
    );
    // A write based on the page as read goes through, a second one with the same sha is stale.
    let mut based = write(repo.id, "Page", "two\n");
    based.expected_sha = Some(first.page.sha.clone());
    let second = wiki::write_page(f.ctx(), &alice, based.clone()).await.unwrap();
    assert_ne!(second.page.sha, first.page.sha);
    assert_eq!(second.page.last_revision.unwrap().summary, "Edit page 'Page'");
    based.content = "three\n".into();
    assert_eq!(
        wiki::write_page(f.ctx(), &alice, based).await.unwrap_err(),
        Error::conflict(codes::PAGE_CHANGED)
    );
    assert_eq!(
        wiki::get_page(f.ctx(), &alice, get(repo.id, "Page"))
            .await
            .unwrap()
            .content,
        "two\n"
    );
    // The same text again changes nothing and makes no commit.
    let same = wiki::write_page(f.ctx(), &alice, write(repo.id, "Page", "two\n"))
        .await
        .unwrap();
    assert!(same.commit.is_none());
    // A page that was never there cannot be "the page I read".
    let mut ghost = write(repo.id, "Ghost", "x");
    ghost.expected_sha = Some(first.page.sha.clone());
    assert_eq!(
        wiki::write_page(f.ctx(), &alice, ghost).await.unwrap_err(),
        Error::conflict(codes::PAGE_CHANGED)
    );
}

#[tokio::test]
async fn pages_are_renamed_and_deleted_with_events() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    wiki::write_page(f.ctx(), &alice, write(repo.id, "Old name", "text\n"))
        .await
        .unwrap();
    wiki::write_page(f.ctx(), &alice, write(repo.id, "Taken", "x\n"))
        .await
        .unwrap();
    f.take_events();

    let rename = |from: &str, to: &str| RenamePage {
        repo: RepoRef::Id(repo.id),
        name: from.into(),
        new_name: to.into(),
        message: None,
        expected_sha: None,
    };
    assert_eq!(
        wiki::rename_page(f.ctx(), &alice, rename("Old name", "Taken"))
            .await
            .unwrap_err(),
        Error::conflict(codes::PAGE_EXISTS)
    );
    assert_eq!(
        wiki::rename_page(f.ctx(), &alice, rename("Nope", "Other"))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert!(matches!(
        wiki::rename_page(f.ctx(), &alice, rename("Old name", "_Sidebar")).await,
        Err(Error::Invalid { .. })
    ));
    let done = wiki::rename_page(f.ctx(), &alice, rename("Old name", "docs/New name"))
        .await
        .unwrap();
    assert_eq!(done.page.name, "docs/New-name");
    assert_eq!(done.page.content, "text\n");
    assert_eq!(names(&f, &alice, repo.id).await, ["docs/New-name", "Taken"]);
    assert_eq!(
        wiki::get_page(f.ctx(), &alice, get(repo.id, "Old name")).await,
        Err(Error::NotFound)
    );

    let delete = |name: &str, sha: Option<String>| DeletePage {
        repo: RepoRef::Id(repo.id),
        name: name.into(),
        message: Some("Remove it".into()),
        expected_sha: sha,
    };
    assert_eq!(
        wiki::delete_page(f.ctx(), &alice, delete("docs/New name", Some("0".repeat(40))))
            .await
            .unwrap_err(),
        Error::conflict(codes::PAGE_CHANGED)
    );
    let gone = wiki::delete_page(f.ctx(), &alice, delete("docs/New name", None))
        .await
        .unwrap();
    assert_eq!(gone.page.content, "text\n");
    assert_eq!(names(&f, &alice, repo.id).await, ["Taken"]);
    assert_eq!(
        wiki::delete_page(f.ctx(), &alice, delete("docs/New name", None))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(kinds(&f), vec!["wiki.changed", "wiki.changed"]);
}

#[tokio::test]
async fn the_wiki_unit_decides_who_reads_and_writes() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let public = f.create(f.alice, "open", Visibility::Public).await;
    let private = f.create(f.alice, "closed", Visibility::Private).await;
    for repo in [&public, &private] {
        wiki::write_page(f.ctx(), &alice, write(repo.id, "Home", "hi\n"))
            .await
            .unwrap();
    }
    // A stranger reads the public wiki, not the private one, and writes neither.
    assert!(
        wiki::get_page(f.ctx(), &bob, get(public.id, "Home"))
            .await
            .is_ok()
    );
    assert!(
        wiki::get_page(f.ctx(), &Actor::Anonymous, get(public.id, "Home"))
            .await
            .is_ok()
    );
    assert_eq!(
        wiki::get_page(f.ctx(), &bob, get(private.id, "Home")).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        wiki::write_page(f.ctx(), &bob, write(public.id, "Home", "x"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        wiki::write_page(f.ctx(), &Actor::Anonymous, write(public.id, "Home", "x"))
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    // A reader still cannot write; a writer can, and is the author of the commit.
    collaborate(&f, private.id, f.bob, Role::Read).await;
    assert!(
        wiki::get_page(f.ctx(), &bob, get(private.id, "Home"))
            .await
            .is_ok()
    );
    assert_eq!(
        wiki::write_page(f.ctx(), &bob, write(private.id, "Home", "x"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    collaborate(&f, public.id, f.bob, Role::Write).await;
    let done = wiki::write_page(f.ctx(), &bob, write(public.id, "Bob", "by bob\n"))
        .await
        .unwrap();
    let revision = done.page.last_revision.unwrap();
    assert_eq!(revision.author_name, "bob");
    assert_eq!(revision.author_email, "bob@example.com");
    // A token needs the write scope.
    let read_token = super::repos::token(f.bob, false, "read:repository", None, false);
    assert!(
        wiki::get_page(f.ctx(), &read_token, get(public.id, "Home"))
            .await
            .is_ok()
    );
    assert_eq!(
        wiki::write_page(f.ctx(), &read_token, write(public.id, "Bob", "y"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn a_unit_that_is_off_hides_the_wiki_and_an_archived_repository_makes_it_read_only() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    wiki::write_page(f.ctx(), &alice, write(repo.id, "Home", "hi\n"))
        .await
        .unwrap();

    repos::archive_repository(f.ctx(), &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert!(
        wiki::get_page(f.ctx(), &alice, get(repo.id, "Home"))
            .await
            .is_ok()
    );
    assert!(matches!(
        wiki::write_page(f.ctx(), &alice, write(repo.id, "Home", "x")).await,
        Err(Error::Conflict { .. })
    ));
    let layout = wiki::get_layout(f.ctx(), &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert!(!layout.can_write);
    repos::unarchive_repository(f.ctx(), &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();

    repos::update_repository_features(
        f.ctx(),
        &alice,
        RepoRef::Id(repo.id),
        UpdateRepositoryFeatures {
            wiki_enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        wiki::get_page(f.ctx(), &alice, get(repo.id, "Home"))
            .await
            .is_err()
    );
    assert!(
        wiki::write_page(f.ctx(), &alice, write(repo.id, "Home", "x"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn images_are_added_checked_and_read_back() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let png: Vec<u8> = [&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], &[0; 16]].concat();
    let upload = |path: &str, data: Vec<u8>| UploadAsset {
        repo: RepoRef::Id(repo.id),
        path: path.into(),
        data,
        message: None,
    };
    assert_eq!(
        wiki::upload_asset(f.ctx(), &alice, upload("images/my logo.png", png.clone()))
            .await
            .unwrap(),
        "images/my-logo.png"
    );
    assert_eq!(
        wiki::upload_asset(f.ctx(), &alice, upload("images/my-logo.png", png.clone()))
            .await
            .unwrap_err(),
        Error::conflict(codes::PAGE_EXISTS)
    );
    for (path, data) in [
        ("x.png", b"not a png".to_vec()),
        ("x.exe", png.clone()),
        ("page.md", png.clone()),
        ("x.png", Vec::new()),
    ] {
        assert!(
            matches!(
                wiki::upload_asset(f.ctx(), &alice, upload(path, data)).await,
                Err(Error::Invalid { .. })
            ),
            "{path}"
        );
    }
    let asset = wiki::read_asset(
        f.ctx(),
        &Actor::Anonymous,
        RepoRef::Id(repo.id),
        "images/my-logo.png",
    )
    .await
    .unwrap();
    assert_eq!(asset.content_type, "image/png");
    assert_eq!(asset.data, png);
    // Pages are not assets, and assets are not pages.
    wiki::write_page(f.ctx(), &alice, write(repo.id, "Home", "x"))
        .await
        .unwrap();
    assert!(matches!(
        wiki::read_asset(f.ctx(), &alice, RepoRef::Id(repo.id), "Home.md").await,
        Err(Error::Invalid { .. })
    ));
    assert_eq!(
        wiki::read_asset(f.ctx(), &alice, RepoRef::Id(repo.id), "Home.png").await,
        Err(Error::NotFound)
    );
    assert_eq!(names(&f, &alice, repo.id).await, ["Home"]);
}

#[tokio::test]
async fn git_access_to_the_wiki_follows_the_wiki_unit() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let wiki_ref = RepoRef::name("alice", "demo.wiki");
    let access = |actor: &Actor, need| {
        let actor = actor.clone();
        let wiki_ref = wiki_ref.clone();
        let ctx = f.ctx().clone();
        async move { git_auth::authorize_access(&ctx, &actor, wiki_ref, need).await }
    };
    // Nothing to fetch before the first page; the repository is not touched.
    assert_eq!(access(&alice, GitNeed::Fetch).await.unwrap_err(), Error::NotFound);
    assert_eq!(
        access(&Actor::Anonymous, GitNeed::Fetch).await.unwrap_err(),
        Error::Unauthenticated
    );
    // A stranger may not push; the owner may, and that makes the repository.
    assert_eq!(access(&bob, GitNeed::Push).await.unwrap_err(), Error::Forbidden);
    assert!(!f.storage().exists(cove_git::wiki_key(repo.id.get())));
    let granted = access(&alice, GitNeed::Push).await.unwrap();
    assert!(granted.wiki);
    assert_eq!(granted.repository.id, repo.id);
    assert!(f.storage().exists(cove_git::wiki_key(repo.id.get())));
    // Now everyone who may read the wiki may fetch it; the code is not affected.
    assert!(access(&bob, GitNeed::Fetch).await.unwrap().wiki);
    assert!(access(&Actor::Anonymous, GitNeed::Fetch).await.unwrap().wiki);
    let code = git_auth::authorize_access(f.ctx(), &bob, RepoRef::name("alice", "demo"), GitNeed::Fetch)
        .await
        .unwrap();
    assert!(!code.wiki);
    // A switched-off unit closes the git door too.
    repos::update_repository_features(
        f.ctx(),
        &alice,
        RepoRef::Id(repo.id),
        UpdateRepositoryFeatures {
            wiki_enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(access(&bob, GitNeed::Fetch).await.is_err());
    assert!(access(&alice, GitNeed::Push).await.is_err());
}

#[tokio::test]
async fn the_wiki_goes_to_the_trash_with_its_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    wiki::write_page(f.ctx(), &alice, write(repo.id, "Home", "hi\n"))
        .await
        .unwrap();
    let key = cove_git::wiki_key(repo.id.get());
    assert!(f.storage().exists(key));
    repos::delete_repository(f.ctx(), &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert!(!f.storage().exists(key));
    assert!(!f.storage().exists(repo.id.get()));
    let trash = f.trash();
    assert_eq!(trash.len(), 2, "{trash:?}");
    assert!(
        trash
            .iter()
            .any(|n| n.ends_with(&format!("-{}.wiki.git", repo.id.get()))),
        "{trash:?}"
    );
}

#[tokio::test]
async fn a_page_has_revisions_that_can_be_compared_and_reverted() {
    use crate::wiki::{CompareRevisions, ListRevisions, RevertPage};

    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let r = RepoRef::Id(repo.id);
    let mut commits = Vec::new();
    for text in ["one\n", "one\ntwo\n", "one\ntwo\nthree\n"] {
        let done = wiki::write_page(f.ctx(), &alice, write(repo.id, "Notes", text))
            .await
            .unwrap();
        commits.push(done.commit.unwrap());
    }
    wiki::write_page(f.ctx(), &alice, write(repo.id, "Other", "x\n"))
        .await
        .unwrap();
    let revisions = |actor: Actor, page: PageRequest| {
        let (f, r) = (&f, r.clone());
        async move {
            wiki::history(
                f.ctx(),
                &actor,
                ListRevisions {
                    repo: r,
                    name: "Notes".into(),
                    page,
                },
            )
            .await
        }
    };

    // Newest first, only the commits of this page, paged.
    let all = revisions(bob.clone(), PageRequest::first()).await.unwrap();
    let listed: Vec<&str> = all.items.iter().map(|v| v.commit.as_str()).collect();
    assert_eq!(
        listed,
        vec![commits[2].as_str(), commits[1].as_str(), commits[0].as_str()]
    );
    assert_eq!(all.items[0].summary, "Edit page 'Notes'");
    let first = revisions(bob.clone(), PageRequest::first().with_limit(2))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let second = revisions(
        bob.clone(),
        PageRequest::after(first.next_cursor.clone().unwrap()).with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].commit, commits[0]);
    assert!(second.next_cursor.is_none());
    // A cursor of another page is refused; a page that never existed is not found.
    let other = wiki::history(
        f.ctx(),
        &bob,
        ListRevisions {
            repo: r.clone(),
            name: "Other".into(),
            page: PageRequest::after(first.next_cursor.unwrap()),
        },
    )
    .await;
    assert!(matches!(other, Err(Error::Invalid { .. })));
    let missing = wiki::history(
        f.ctx(),
        &bob,
        ListRevisions {
            repo: r.clone(),
            name: "Nope".into(),
            page: PageRequest::first(),
        },
    )
    .await;
    assert_eq!(missing, Err(Error::NotFound));

    // The comparison of two revisions, and of a revision with its parent.
    let compare = |from: Option<&str>, to: Option<&str>| {
        wiki::compare_revisions(
            f.ctx(),
            &bob,
            CompareRevisions {
                repo: r.clone(),
                name: "Notes".into(),
                from: from.map(str::to_owned),
                to: to.map(str::to_owned),
            },
        )
    };
    let wide = compare(Some(&commits[0]), Some(&commits[2])).await.unwrap();
    let file = wide.file.unwrap();
    assert_eq!(file.path, "Notes.md");
    assert_eq!(file.insertions, Some(2));
    assert_eq!(wide.from.as_deref(), Some(commits[0].as_str()));
    let step = compare(None, Some(&commits[1])).await.unwrap();
    assert_eq!(step.file.unwrap().insertions, Some(1));
    let created = compare(None, Some(&commits[0])).await.unwrap();
    assert_eq!(created.from, None);
    assert_eq!(created.file.unwrap().insertions, Some(1));
    let same = compare(Some(&commits[2]), None).await.unwrap();
    assert!(same.file.is_none());
    assert!(matches!(
        compare(Some("main"), None).await,
        Err(Error::Invalid { .. })
    ));

    // Revert: a new commit with the old text; writers only; the event says where it came from.
    let revert = |actor: Actor, revision: &str, sha: Option<String>| {
        let (f, r, revision) = (&f, r.clone(), revision.to_owned());
        async move {
            wiki::revert_page(
                f.ctx(),
                &actor,
                RevertPage {
                    repo: r,
                    name: "Notes".into(),
                    revision,
                    message: None,
                    expected_sha: sha,
                },
            )
            .await
        }
    };
    f.take_events();
    assert_eq!(
        revert(bob.clone(), &commits[0], None).await,
        Err(Error::Forbidden)
    );
    let stale = wiki::get_page(f.ctx(), &alice, get(repo.id, "Notes"))
        .await
        .unwrap()
        .sha;
    let done = revert(alice.clone(), &commits[0], Some(stale)).await.unwrap();
    assert_eq!(done.page.content, "one\n");
    assert!(done.commit.is_some());
    assert_eq!(kinds(&f), vec!["wiki.changed"]);
    let after = revisions(alice.clone(), PageRequest::first()).await.unwrap();
    assert_eq!(after.items.len(), 4);
    assert!(after.items[0].summary.starts_with("Revert page 'Notes' to "));
    // The same text again commits nothing; a stale blob is refused; bad input is refused.
    let again = revert(alice.clone(), &commits[0], None).await.unwrap();
    assert_eq!(again.commit, None);
    assert_eq!(
        revert(alice.clone(), &commits[2], Some("0".repeat(40))).await,
        Err(Error::conflict(codes::PAGE_CHANGED))
    );
    assert!(matches!(
        revert(alice.clone(), "HEAD", None).await,
        Err(Error::Invalid { .. })
    ));
    // A deleted page comes back.
    wiki::delete_page(
        f.ctx(),
        &alice,
        DeletePage {
            repo: r.clone(),
            name: "Notes".into(),
            message: None,
            expected_sha: None,
        },
    )
    .await
    .unwrap();
    assert!(revisions(bob.clone(), PageRequest::first()).await.is_ok());
    let back = revert(alice.clone(), &commits[1], None).await.unwrap();
    assert_eq!(back.page.content, "one\ntwo\n");
}

#[tokio::test]
async fn pages_are_found_by_their_text() {
    use crate::wiki::SearchPages;

    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    // A wiki that does not exist has no hits.
    assert!(
        search(&f, repo.id, &bob, "needle", PageRequest::first())
            .await
            .unwrap()
            .items
            .is_empty()
    );
    for (name, text) in [
        ("Home", "welcome\nA Needle here\n"),
        ("guide/Install", "no match\n"),
        ("guide/Tools", "needle one\nneedle two\nx\n"),
        ("Zeta", "another NEEDLE\n"),
    ] {
        wiki::write_page(f.ctx(), &alice, write(repo.id, name, text))
            .await
            .unwrap();
    }
    wiki::upload_asset(
        f.ctx(),
        &alice,
        UploadAsset {
            repo: RepoRef::Id(repo.id),
            path: "images/needle.png".into(),
            data: [&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A][..], &[0; 16]].concat(),
            message: None,
        },
    )
    .await
    .unwrap();

    // Case does not matter; one hit per page with its lines; pictures are not pages.
    let hits = search(&f, repo.id, &bob, "needle", PageRequest::first())
        .await
        .unwrap();
    let found: Vec<(&str, usize)> = hits.items.iter().map(|h| (h.name.as_str(), h.matches)).collect();
    assert_eq!(found, vec![("Home", 1), ("Zeta", 1), ("guide/Tools", 2)]);
    assert_eq!(hits.items[0].lines[0].line, 2);
    assert_eq!(hits.items[0].lines[0].text, "A Needle here");
    assert_eq!(hits.items[2].title, "Tools");

    // Paged: the cursor continues, and belongs to its query.
    let first = search(&f, repo.id, &bob, "needle", PageRequest::first().with_limit(2))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    let second = search(
        &f,
        repo.id,
        &bob,
        "needle",
        PageRequest::after(first.next_cursor.clone().unwrap()).with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].name, "guide/Tools");
    assert!(second.next_cursor.is_none());
    assert!(matches!(
        search(
            &f,
            repo.id,
            &bob,
            "other",
            PageRequest::after(first.next_cursor.unwrap())
        )
        .await,
        Err(Error::Invalid { .. })
    ));

    // Bad queries; a private wiki is hidden.
    assert!(matches!(
        search(&f, repo.id, &bob, "  ", PageRequest::first()).await,
        Err(Error::Invalid { .. })
    ));
    assert!(matches!(
        search(&f, repo.id, &bob, &"x".repeat(300), PageRequest::first()).await,
        Err(Error::Invalid { .. })
    ));
    assert!(
        search(&f, repo.id, &Actor::Anonymous, "needle", PageRequest::first())
            .await
            .is_ok()
    );
    let private = f.create(f.alice, "closed", Visibility::Private).await;
    assert_eq!(
        wiki::search_pages(
            f.ctx(),
            &bob,
            SearchPages {
                repo: RepoRef::Id(private.id),
                query: "x".into(),
                page: PageRequest::first(),
            },
        )
        .await,
        Err(Error::NotFound)
    );
}

async fn search(
    f: &Fixture,
    repo: RepoId,
    actor: &Actor,
    query: &str,
    page: PageRequest,
) -> Result<crate::Page<wiki::WikiHit>, Error> {
    wiki::search_pages(
        f.ctx(),
        actor,
        wiki::SearchPages {
            repo: RepoRef::Id(repo),
            query: query.into(),
            page,
        },
    )
    .await
}
