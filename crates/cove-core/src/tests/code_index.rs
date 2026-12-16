//! Indexed code search across repositories (E16.2): the index follows the default branch (updates on push,
//! unchanged files are not read again, removed files leave), the limits and exclusions, and the permission
//! filtering of every hit.

use cove_git::code::TestEdit;
use cove_git::{GitRepo, repo_path};

use super::repos::{Fixture, token, user};
use super::repos_access::collaborate;
use crate::instance::{self, UpdateInstanceSettings};
use crate::repos::{RepoRef, Role, Visibility};
use crate::search::index::{self, CodeHit, CodeIndexSearch, Updated};
use crate::search::{self, Results, SearchKind};
use crate::{Actor, Error, PageRequest, codes};

const T: i64 = 1_767_225_600;

async fn enable(f: &Fixture) {
    instance::update_instance_settings(
        f.ctx(),
        &Actor::System,
        UpdateInstanceSettings {
            code_search_enabled: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

fn git_of(f: &Fixture, repo: &crate::repos::Repository) -> GitRepo {
    GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap()
}

/// A repository of alice with a few files, indexed.
async fn indexed(f: &Fixture, name: &str, visibility: Visibility) -> crate::repos::Repository {
    let repo = f.create(f.alice, name, visibility).await;
    git_of(f, &repo)
        .test_commit(
            "main",
            &[
                TestEdit::file("README.md", "# Demo\nUse the Widget here.\n"),
                TestEdit::file(
                    "src/lib.rs",
                    "pub fn widget() {}\npub fn other() {}\n// WIDGET again\n",
                ),
                TestEdit::file("src/app.py", "def widget():\n    pass\n"),
                TestEdit::file("blob.bin", "\0widget\0"),
                TestEdit::file("node_modules/dep/index.js", "widget();\n"),
                TestEdit::file("big.txt", format!("widget {}", "x".repeat(300 * 1024))),
                TestEdit::file("latin1.txt", b"widget \xe9\n"),
            ],
            "first",
            T,
        )
        .unwrap();
    assert!(matches!(
        index::update_repository(f.ctx(), repo.id).await.unwrap(),
        Updated::Stored { .. }
    ));
    repo
}

fn query(text: &str) -> CodeIndexSearch {
    CodeIndexSearch {
        query: text.to_owned(),
        ..Default::default()
    }
}

async fn find(f: &Fixture, actor: &Actor, input: CodeIndexSearch) -> Result<Vec<CodeHit>, Error> {
    let mut hits = Vec::new();
    let mut page = PageRequest::first().with_limit(2);
    loop {
        let got = index::search_code_index(f.ctx(), actor, input.clone(), page).await?;
        hits.extend(got.items);
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(2),
            None => return Ok(hits),
        }
    }
}

fn paths(hits: &[CodeHit]) -> Vec<String> {
    hits.iter()
        .map(|h| format!("{}/{}:{}", h.repository.owner, h.repository.name, h.path))
        .collect()
}

#[tokio::test]
async fn nothing_is_indexed_or_searched_until_the_instance_opts_in() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    git_of(&f, &repo)
        .test_commit("main", &[TestEdit::file("a.txt", "widget\n")], "first", T)
        .unwrap();
    assert_eq!(
        index::update_repository(f.ctx(), repo.id).await.unwrap(),
        Updated::Disabled
    );
    let alice = user(f.alice, false);
    assert_eq!(
        index::search_code_index(f.ctx(), &alice, query("widget"), PageRequest::first())
            .await
            .unwrap_err(),
        Error::conflict(codes::DISABLED)
    );
    let global = search::search(f.ctx(), &alice, "widget", SearchKind::Code, PageRequest::first()).await;
    assert_eq!(global.unwrap_err(), Error::conflict(codes::DISABLED));
}

#[tokio::test]
async fn text_files_of_the_default_branch_are_found_by_substring() {
    let f = Fixture::new().await;
    enable(&f).await;
    indexed(&f, "demo", Visibility::Public).await;
    let alice = user(f.alice, false);
    // Any case, as a substring; binary, too large, not UTF-8 and vendored files are not in the index.
    let hits = find(&f, &alice, query("WIDGET")).await.unwrap();
    assert_eq!(
        paths(&hits),
        [
            "alice/demo:README.md",
            "alice/demo:src/app.py",
            "alice/demo:src/lib.rs"
        ]
    );
    let lib = hits.iter().find(|h| h.path == "src/lib.rs").unwrap();
    assert_eq!(lib.language, "rust");
    assert_eq!(lib.matching_lines, 2);
    assert_eq!(lib.lines[0].number, 1);
    assert_eq!(lib.lines[0].text, "pub fn widget() {}");
    assert_eq!(lib.lines[0].ranges, [(7, 13)]);
    assert_eq!(lib.lines[1].number, 3);
    assert_eq!(find(&f, &alice, query("idge")).await.unwrap().len(), 3);
    // Filters.
    let rust = CodeIndexSearch {
        language: Some("Rust".into()),
        ..query("widget")
    };
    assert_eq!(
        paths(&find(&f, &alice, rust).await.unwrap()),
        ["alice/demo:src/lib.rs"]
    );
    let under_src = CodeIndexSearch {
        path: Some("SRC/".into()),
        ..query("widget")
    };
    assert_eq!(find(&f, &alice, under_src).await.unwrap().len(), 2);
    let elsewhere = CodeIndexSearch {
        owner: Some("bob".into()),
        ..query("widget")
    };
    assert!(find(&f, &alice, elsewhere).await.unwrap().is_empty());
    let one = CodeIndexSearch {
        repo: Some(("Alice".into(), "Demo".into())),
        ..query("widget")
    };
    assert_eq!(find(&f, &alice, one).await.unwrap().len(), 3);
    // The query qualifiers reach the same index through the global search.
    let Results::Code(page) = search::search(
        f.ctx(),
        &alice,
        "widget language:python repo:alice/demo",
        SearchKind::Code,
        PageRequest::first(),
    )
    .await
    .unwrap() else {
        panic!("not code");
    };
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].path, "src/app.py");
    // Query validation.
    for (text, code) in [
        ("  ", codes::REQUIRED),
        ("ab", codes::TOO_SHORT),
        ("two\nlines", codes::INVALID),
    ] {
        let error = index::search_code_index(f.ctx(), &alice, query(text), PageRequest::first())
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::Invalid { ref fields } if fields[0].code == code),
            "{text:?}"
        );
    }
    assert!(
        find(&f, &alice, query("nothing like this"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn pushes_update_the_index_and_unchanged_files_are_not_read_again() {
    let f = Fixture::new().await;
    enable(&f).await;
    let repo = indexed(&f, "demo", Visibility::Public).await;
    let alice = user(f.alice, false);
    // The same tip: nothing to do.
    assert_eq!(
        index::update_repository(f.ctx(), repo.id).await.unwrap(),
        Updated::Current
    );
    // A push: one file changes, one is added, one is removed.
    git_of(&f, &repo)
        .test_commit(
            "main",
            &[
                TestEdit::file("src/lib.rs", "pub fn gadget() {}\n"),
                TestEdit::file("docs/new.md", "A gadget guide\n"),
                TestEdit::Remove("src/app.py".into()),
            ],
            "second",
            T + 10,
        )
        .unwrap();
    let Updated::Stored { changed, files } = index::update_repository(f.ctx(), repo.id).await.unwrap() else {
        panic!("not stored");
    };
    assert_eq!((changed, files), (2, 3));
    assert_eq!(
        paths(&find(&f, &alice, query("gadget")).await.unwrap()),
        ["alice/demo:docs/new.md", "alice/demo:src/lib.rs"]
    );
    // The removed file and the old text of the changed file are gone.
    assert_eq!(
        paths(&find(&f, &alice, query("widget")).await.unwrap()),
        ["alice/demo:README.md"]
    );
    // Another branch is not indexed.
    git_of(&f, &repo)
        .test_commit(
            "topic",
            &[TestEdit::file("t.txt", "onlytopic\n")],
            "topic",
            T + 20,
        )
        .unwrap();
    assert_eq!(
        index::update_repository(f.ctx(), repo.id).await.unwrap(),
        Updated::Current
    );
    assert!(find(&f, &alice, query("onlytopic")).await.unwrap().is_empty());
    let totals = index::index_totals(f.ctx(), &Actor::System).await.unwrap();
    assert_eq!((totals.repositories, totals.files), (1, 3));
}

#[tokio::test]
async fn the_index_goes_with_the_repository_and_with_the_setting() {
    let f = Fixture::new().await;
    enable(&f).await;
    let repo = indexed(&f, "demo", Visibility::Public).await;
    let alice = user(f.alice, false);
    assert!(!find(&f, &alice, query("widget")).await.unwrap().is_empty());
    // Switching the setting off and running the sync job removes the index.
    instance::update_instance_settings(
        f.ctx(),
        &Actor::System,
        UpdateInstanceSettings {
            code_search_enabled: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    index::run_sync_job(f.ctx()).await.unwrap();
    assert_eq!(
        index::index_totals(f.ctx(), &Actor::System).await.unwrap().files,
        0
    );
    // On again: the sync job queues the repository, the update job rebuilds it.
    enable(&f).await;
    index::run_sync_job(f.ctx()).await.unwrap();
    index::run_job(f.ctx(), &format!("{{\"repo\": {}}}", repo.id.get()))
        .await
        .unwrap();
    assert!(!find(&f, &alice, query("widget")).await.unwrap().is_empty());
    // Payload failures: permanent for a payload that does not parse, success for a repository that is gone.
    assert!(!index::run_job(f.ctx(), "{").await.unwrap_err().retryable);
    index::run_job(f.ctx(), "{\"repo\": 99999}").await.unwrap();
    // Deleting the repository removes its files.
    crate::repos::delete_repository(f.ctx(), &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();
    assert_eq!(
        index::index_totals(f.ctx(), &Actor::System).await.unwrap().files,
        0
    );
}

#[tokio::test]
async fn hits_respect_the_read_permissions_of_each_repository() {
    let f = Fixture::new().await;
    enable(&f).await;
    let public = indexed(&f, "open", Visibility::Public).await;
    let secret = indexed(&f, "secret", Visibility::Private).await;
    let bob = user(f.bob, false);
    let alice = user(f.alice, false);
    let admin = user(f.admin, true);
    let everything = [
        "alice/open:README.md",
        "alice/open:src/app.py",
        "alice/open:src/lib.rs",
    ];
    let both: Vec<String> = [
        &everything[..],
        &[
            "alice/secret:README.md",
            "alice/secret:src/app.py",
            "alice/secret:src/lib.rs",
        ][..],
    ]
    .concat()
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(paths(&find(&f, &alice, query("widget")).await.unwrap()), both);
    assert_eq!(paths(&find(&f, &admin, query("widget")).await.unwrap()), both);
    for actor in [&bob, &Actor::Anonymous] {
        assert_eq!(
            paths(&find(&f, actor, query("widget")).await.unwrap()),
            everything
        );
        // Naming the private repository changes nothing.
        let named = CodeIndexSearch {
            repo: Some(("alice".into(), "secret".into())),
            ..query("widget")
        };
        assert!(find(&f, actor, named).await.unwrap().is_empty());
    }
    // A reader sees it; a token restricted to the public repository does not.
    collaborate(&f, secret.id, f.bob, Role::Read).await;
    assert_eq!(paths(&find(&f, &bob, query("widget")).await.unwrap()), both);
    let restricted = token(f.bob, false, "read:repository", Some(&[public.id]), true);
    assert_eq!(
        paths(&find(&f, &restricted, query("widget")).await.unwrap()),
        everything
    );
    let no_scope = token(f.bob, false, "read:issue", None, true);
    assert_eq!(
        index::search_code_index(f.ctx(), &no_scope, query("widget"), PageRequest::first())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    // Making the repository private again hides it at once: the filter is part of the query.
    let preview =
        crate::repos::preview_visibility_change(f.ctx(), &alice, RepoRef::Id(public.id), Visibility::Private)
            .await
            .unwrap();
    crate::repos::change_visibility(
        f.ctx(),
        &alice,
        crate::repos::ChangeVisibility {
            repo: RepoRef::Id(public.id),
            visibility: Visibility::Private,
            confirm: preview.confirm,
        },
    )
    .await
    .unwrap();
    assert!(
        find(&f, &Actor::Anonymous, query("widget"))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn an_instance_that_hides_discovery_hides_code_search_from_anonymous_visitors() {
    let f = Fixture::new().await;
    enable(&f).await;
    indexed(&f, "demo", Visibility::Public).await;
    instance::update_instance_settings(
        f.ctx(),
        &Actor::System,
        UpdateInstanceSettings {
            discovery_requires_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        index::search_code_index(f.ctx(), &Actor::Anonymous, query("widget"), PageRequest::first())
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
}
