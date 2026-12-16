//! E16.1 through a real server: the search page with tabs, qualifiers and what outsiders do not see.

use cove_core::issues::{self, CreateIssue};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx, Scopes};
use cove_test::{TestClient, TestServer};

const PASSWORD: &str = "a long setup passphrase";

async fn user(ctx: &Ctx, name: &str) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(ctx, &Actor::System, input).await.unwrap();
}

async fn sign_in(client: &TestClient, login: &str) {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
}

/// The actor of a user, through a token with every scope.
async fn actor(ctx: &Ctx, name: &str, token: &str) -> Actor {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(UserRef::Name(name.to_owned())),
            name: token.into(),
            scopes: Scopes::parse("all").unwrap(),
            ..CreateToken::default()
        },
    )
    .await
    .unwrap();
    tokens::authenticate_token(ctx, created.secret.expose())
        .await
        .unwrap()
}

/// alice owns the public `demo` and the private `secret`, each with a crash issue.
async fn world() -> TestServer {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    for name in ["alice", "bob"] {
        user(ctx, name).await;
    }
    let alice = actor(ctx, "alice", "world").await;
    for (name, visibility) in [("demo", Visibility::Public), ("secret", Visibility::Private)] {
        let input = CreateRepository {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: name.to_owned(),
            visibility,
            ..Default::default()
        };
        repos::create_repository(ctx, &Actor::System, input)
            .await
            .unwrap();
        for title in ["Crash on start", "Slow start"] {
            let issue = CreateIssue {
                repo: RepoRef::name("alice", name),
                title: title.to_owned(),
                body: String::new(),
            };
            issues::create_issue(ctx, &alice, issue).await.unwrap();
        }
    }
    server
}

#[tokio::test]
async fn an_empty_query_shows_the_syntax_help() {
    let server = world().await;
    let page = server.client().get_page("/search").await;
    page.assert_exists("#search-form input[name=q]");
    page.assert_exists(".search-help");
    page.assert_exists(".tabs .tab");
}

#[tokio::test]
async fn the_overview_has_sections_and_the_tabs_page() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let page = alice.get_page("/search?q=crash").await;
    assert_eq!(page.count(".search-section .list li"), 2);
    let titles = page.texts(".search-section .list-title");
    assert!(titles.iter().all(|t| t == "Crash on start"));

    let tab = alice.get_page("/search?q=crash&kind=issues").await;
    assert_eq!(tab.count(".list li"), 2);
    // Qualifiers go through the same page.
    let one = alice
        .get_page("/search?q=crash+repo%3Aalice%2Fdemo&kind=issues")
        .await;
    assert_eq!(one.count(".list li"), 1);
    assert!(
        one.attr(".list-title", "href")
            .unwrap()
            .starts_with("/alice/demo/issues/")
    );
    let none = alice.get_page("/search?q=nothing-like-this&kind=issues").await;
    none.assert_exists("#empty");
}

#[tokio::test]
async fn private_repositories_do_not_show_to_outsiders() {
    let server = world().await;
    let bob = server.client();
    sign_in(&bob, "bob").await;
    for client in [&bob, &server.client()] {
        let page = client.get_page("/search?q=crash&kind=issues").await;
        assert_eq!(page.count(".list li"), 1);
        assert!(page.html(".list").iter().all(|h| !h.contains("alice/secret")));
        let named = client
            .get_page("/search?q=crash+repo%3Aalice%2Fsecret&kind=issues")
            .await;
        named.assert_exists("#empty");
        let repos = client.get_page("/search?q=secret&kind=repositories").await;
        repos.assert_exists("#empty");
    }
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let mine = alice.get_page("/search?q=secret&kind=repositories").await;
    assert_eq!(mine.count(".list li"), 1);
}

#[tokio::test]
async fn the_page_pages_with_a_cursor() {
    let server = world().await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    // Twenty issues of one repository: the page size is 20, so a second page exists.
    let ctx = server.services();
    let alice_actor = actor(ctx, "alice", "paging").await;
    for n in 0..21 {
        let issue = CreateIssue {
            repo: RepoRef::name("alice", "demo"),
            title: format!("Extra {n}"),
            body: String::new(),
        };
        issues::create_issue(ctx, &alice_actor, issue).await.unwrap();
    }
    let first = alice.get_page("/search?q=extra&kind=issues").await;
    assert_eq!(first.count(".list li"), 20);
    let next = first.attr("#next-page", "href").unwrap();
    let second = alice.get_page(&next).await;
    assert_eq!(second.count(".list li"), 1);
    second.assert_exists("#pager");
}

/// Writes `a.rs` and `b.txt` into the default branch of `alice/<name>`.
async fn write_code(ctx: &Ctx, name: &str) {
    use cove_core::code_write::{CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp, commit_files};
    let file = |path: &str, text: &str| FileOp::Write {
        path: path.into(),
        content: FileData::Text(text.to_owned()),
        mode: None,
        expect: ExpectedFile::Any,
    };
    let outcome = commit_files(
        ctx,
        &Actor::System,
        CommitFiles {
            repo: RepoRef::name("alice", name),
            branch: "main".to_owned(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![
                file("src/a.rs", "fn needle() {}\nfn other() {}\nlet <b> = NEEDLE;\n"),
                file("b.txt", "nothing here\n"),
            ],
            message: "code".to_owned(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
}

#[tokio::test]
async fn the_code_tab_is_opt_in_and_hides_private_repositories() {
    use cove_core::instance::{self, UpdateInstanceSettings};
    use cove_core::search::index;

    let server = world().await;
    let ctx = server.services();
    for name in ["demo", "secret"] {
        write_code(ctx, name).await;
    }
    let alice = server.client();
    sign_in(&alice, "alice").await;
    // Off: no tab, and kind=code is the overview.
    let page = alice.get_page("/search?q=needle&kind=code").await;
    assert!(page.texts(".tabs .tab").iter().all(|t| t != "Code"));
    assert_eq!(page.count(".code-hit"), 0);

    instance::update_instance_settings(
        ctx,
        &Actor::System,
        UpdateInstanceSettings {
            code_search_enabled: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for name in ["demo", "secret"] {
        let repo = repos::get_repository(ctx, &Actor::System, RepoRef::name("alice", name))
            .await
            .unwrap();
        index::update_repository(ctx, repo.id).await.unwrap();
    }
    let page = alice.get_page("/search?q=needle&kind=code").await;
    assert!(page.texts(".tabs .tab").iter().any(|t| t == "Code"));
    assert_eq!(page.count(".code-hit"), 2);
    // The match is marked, the text is escaped, the link goes to the line.
    assert!(page.texts(".code-hit mark").iter().any(|t| t == "NEEDLE"));
    assert!(
        page.html(".code-hit-text")
            .iter()
            .any(|h| h.contains("&lt;b&gt;"))
    );
    assert!(
        page.attr(".code-hit .code-hit-no a", "href")
            .unwrap()
            .starts_with("/alice/demo/src/branch/main/src/a.rs#L")
    );
    // The overview has a section; a qualifier narrows the search.
    let all = alice.get_page("/search?q=needle").await;
    assert_eq!(all.count(".code-hit"), 2);
    let one = alice
        .get_page("/search?q=needle+repo%3Aalice%2Fdemo&kind=code")
        .await;
    assert_eq!(one.count(".code-hit"), 1);
    // Outsiders see the public repository only.
    let bob = server.client();
    sign_in(&bob, "bob").await;
    for client in [&bob, &server.client()] {
        let page = client.get_page("/search?q=needle&kind=code").await;
        assert_eq!(page.count(".code-hit"), 1);
        assert!(
            page.html(".code-hits")
                .iter()
                .all(|h| !h.contains("alice/secret"))
        );
    }
}

#[tokio::test]
async fn one_repository_is_searched_live_with_filters() {
    let server = world().await;
    let ctx = server.services();
    write_code(ctx, "demo").await;
    write_code(ctx, "secret").await;
    let bob = server.client();
    sign_in(&bob, "bob").await;
    let page = bob.get_page("/alice/demo/search?q=needle").await;
    assert_eq!(page.count(".code-hit"), 1);
    assert_eq!(page.count(".code-hit-text mark"), 2);
    assert!(
        page.attr(".code-hit-head a", "href")
            .unwrap()
            .starts_with("/alice/demo/src/branch/main/src/a.rs")
    );
    // Filters: a directory and a file glob that exclude the file; a regular expression; a bad one.
    let none = bob.get_page("/alice/demo/search?q=needle&glob=*.txt").await;
    none.assert_exists("#empty");
    let dir = bob.get_page("/alice/demo/search?q=needle&path=src").await;
    assert_eq!(dir.count(".code-hit"), 1);
    let regex = bob
        .get_page("/alice/demo/search?q=n.edle%5Cb&regex=1&case=1")
        .await;
    assert_eq!(regex.count(".code-hit"), 1);
    let bad = bob.get_page("/alice/demo/search?q=%28&regex=1").await;
    bad.assert_exists("#search-error");
    // The private repository does not exist for bob; the empty form works for anyone.
    bob.get("/alice/secret/search?q=needle").await.assert_status(404);
    bob.get_page("/alice/demo/search")
        .await
        .assert_exists("#repo-search-q");
}

#[tokio::test]
async fn the_palette_answers_with_what_the_viewer_may_read() {
    let server = world().await;
    let ctx = server.services();
    write_code(ctx, "demo").await;
    write_code(ctx, "secret").await;
    let alice = server.client();
    sign_in(&alice, "alice").await;
    let json = |text: String| serde_json::from_str::<serde_json::Value>(&text).unwrap();
    let titles = |value: &serde_json::Value| -> Vec<String> {
        value["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| format!("{}:{}", i["kind"].as_str().unwrap(), i["title"].as_str().unwrap()))
            .collect()
    };
    let mine = json(alice.get("/-/palette?q=demo&repo=alice/demo").await.text());
    assert!(
        titles(&mine).contains(&"repository:alice/demo".to_owned()),
        "{mine}"
    );
    let files = json(alice.get("/-/palette?q=a.rs&repo=alice/demo").await.text());
    assert!(titles(&files).contains(&"file:src/a.rs".to_owned()), "{files}");
    let branches = json(alice.get("/-/palette?q=mai&repo=alice/demo").await.text());
    assert!(
        titles(&branches).contains(&"branch:main".to_owned()),
        "{branches}"
    );
    let issues = json(alice.get("/-/palette?q=crash").await.text());
    assert_eq!(
        titles(&issues).iter().filter(|t| t.starts_with("issue:")).count(),
        2
    );

    // Outsiders get neither the private repository nor its files and issues; an empty query gives nothing.
    let anonymous = server.client();
    for url in [
        "/-/palette?q=secret&repo=alice/secret",
        "/-/palette?q=a.rs&repo=alice/secret",
        "/-/palette?q=crash",
    ] {
        let value = json(anonymous.get(url).await.text());
        assert!(
            titles(&value)
                .iter()
                .all(|t| !t.contains("secret") && !t.contains("src/a.rs")),
            "{url}: {value}"
        );
    }
    assert!(
        json(alice.get("/-/palette?q=").await.text())["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Every page carries the dialogs for signed-in and anonymous visitors.
    let page = alice.get_page("/").await;
    page.assert_exists("dialog#palette #palette-input");
    page.assert_exists("dialog#shortcuts");
    anonymous
        .get_page("/search")
        .await
        .assert_exists("dialog#palette");
}
