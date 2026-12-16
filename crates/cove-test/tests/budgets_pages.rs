//! Page budgets (E24.8, docs/dev/budgets.md): the code pages over HTTP on the reference repository of the
//! selected profile: server time, store queries and response size, and the conditional request that answers
//! `304 Not Modified` for an unchanged tip. The limits are `pages.*` in `crates/cove-test/budgets.toml`.

use cove_core::code::{self, EntryKind, ListDirectory};
use cove_core::repos::RepoRef;
use cove_core::users::{self, CreateUser};
use cove_core::{Actor, PageRequest};
use cove_test::budget::BudgetHarness;
use cove_test::{TestClient, TestResponse};

/// A page request measured as the budget wants it: the response and its size.
async fn get(client: &TestClient, path: &str) -> (TestResponse, u64) {
    let response = client.get(path).await;
    let bytes = response.body().len() as u64;
    (response, bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_pages() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    // Without an administrator every page leads to the setup.
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.org".into(),
            password: Some(users::Password::new("a long setup passphrase")),
            ..Default::default()
        },
    )
    .await
    .expect("bootstrap an administrator");
    let client = h.server.client();
    let m = &h.reference.manifest;
    let base = format!("/{}/reference", h.owner);

    // The home page, cold (the last-commit cache fills) and warm (the cache answers).
    let cold = h.check("pages.home", async { get(&client, &base).await }).await;
    cold.assert_status(200);
    let page = cold.page();
    page.assert_exists("#tree")
        .assert_exists("#commit-bar")
        .assert_exists("#readme");
    let warm = h.check("pages.home", async { get(&client, &base).await }).await;
    warm.assert_status(200);
    // Whatever the cold page did not reach is in the cache or its job by now: the page is complete or
    // carries the deferred fragment; it is never wrong.
    assert!(
        warm.header("etag").is_some() || warm.page().exists("#tree-list[data-defer]"),
        "a final page has an ETag"
    );

    // A directory below the root, and the directory of the 40-levels-deep file.
    let root = code::list_directory(
        ctx,
        &h.actor(),
        ListDirectory {
            repo: RepoRef::name(&h.owner, "reference"),
            rev: None,
            path: String::new(),
            last_commits: false,
            page: PageRequest::first().with_limit(100),
        },
    )
    .await
    .expect("list the root");
    let dir = root
        .entries
        .items
        .iter()
        .find(|e| e.kind == EntryKind::Directory)
        .expect("the root has a directory");
    let tree = format!("{base}/src/branch/main/{}", dir.path);
    let listing = h.check("pages.tree", async { get(&client, &tree).await }).await;
    listing.assert_status(200);
    listing.page().assert_exists("#tree");
    let parent = m.deep_file.rsplit_once('/').map_or("", |(dir, _)| dir);
    let deep = format!("{base}/src/branch/main/{parent}");
    let deep_page = h
        .check("pages.tree_deep", async { get(&client, &deep).await })
        .await;
    deep_page.assert_status(200);
    deep_page.page().assert_exists("#tree");

    // The switcher's list of branches and of tags.
    for kind in ["branch", "tag"] {
        let refs = h
            .check("pages.refs", async {
                get(&client, &format!("{base}/-/refs?kind={kind}")).await
            })
            .await;
        refs.assert_status(200);
        refs.page().assert_exists("#ref-items");
    }

    // A conditional request for an unchanged tip is a 304 without the git work. Two tries: the time bucket
    // that is part of the tag may turn between the two requests.
    let mut answered = false;
    for _ in 0..2 {
        let first = client.get(&tree).await;
        let Some(tag) = first.header("etag").map(str::to_owned) else {
            // The page was not final yet (its job still runs): ask again.
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            continue;
        };
        let response = h
            .check("pages.not_modified", async {
                let response = client
                    .send(
                        client
                            .reqwest()
                            .get(client.url(&tree))
                            .header("if-none-match", &tag),
                    )
                    .await;
                let bytes = response.body().len() as u64;
                (response, bytes)
            })
            .await;
        if response.status() == 304 {
            assert!(response.body().is_empty());
            answered = true;
            break;
        }
    }
    assert!(answered, "an unchanged tip answers 304");

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commit_page() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.org".into(),
            password: Some(users::Password::new("a long setup passphrase")),
            ..Default::default()
        },
    )
    .await
    .expect("bootstrap an administrator");
    let client = h.server.client();
    let m = &h.reference.manifest;
    let path = format!("/{}/reference/commit/{}", h.owner, m.tip);
    let page = h.check("pages.commit", async { get(&client, &path).await }).await;
    page.assert_status(200);
    page.page()
        .assert_exists("#commit-subject")
        .assert_exists("#diff");
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compare_page() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.org".into(),
            password: Some(users::Password::new("a long setup passphrase")),
            ..Default::default()
        },
    )
    .await
    .expect("bootstrap an administrator");
    let client = h.server.client();
    let path = format!("/{}/reference/compare/main...feature/alpha/one", h.owner);
    let page = h
        .check("pages.compare", async { get(&client, &path).await })
        .await;
    page.assert_status(200);
    page.page()
        .assert_exists("#compare-summary")
        .assert_exists("#diff");
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pull_request_pages() {
    use cove_core::pulls::{self, CreatePullRequest};
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.org".into(),
            password: Some(users::Password::new("a long setup passphrase")),
            ..Default::default()
        },
    )
    .await
    .expect("bootstrap an administrator");
    // Pull requests from the reference branches into main, opened by the owner.
    let created = cove_core::tokens::create_token(
        ctx,
        &Actor::System,
        cove_core::tokens::CreateToken {
            user: Some(cove_core::users::UserRef::Name("alice".into())),
            name: "budget".into(),
            scopes: cove_core::Scopes::parse("all").unwrap(),
            ..Default::default()
        },
    )
    .await
    .expect("create a token");
    let alice = cove_core::tokens::authenticate_token(ctx, created.secret.expose())
        .await
        .expect("authenticate");
    let mut first = 0;
    for (i, head) in ["feature/alpha/one", "feature/beta", "release/1.0"]
        .iter()
        .enumerate()
    {
        let created = pulls::create_pull_request(
            ctx,
            &alice,
            CreatePullRequest {
                repo: RepoRef::name(&h.owner, "reference"),
                head_repo: None,
                head: (*head).to_owned(),
                base: Some("main".to_owned()),
                title: Some(format!("Pull request {i}")),
                body: None,
                draft: i == 1,
            },
        )
        .await;
        // A reference branch that is already in main has nothing to propose.
        let Ok(pull) = created else { continue };
        if first == 0 {
            first = pull.issue.number;
        }
    }
    let client = h.server.client();
    let list = format!("/{}/reference/pulls?state=all", h.owner);
    let page = h.check("pages.pulls", async { get(&client, &list).await }).await;
    page.assert_status(200);
    page.page().assert_exists("#pull-list");
    assert!(first > 0, "at least one reference branch has changes");
    {
        let one = format!("/{}/reference/pulls/{first}", h.owner);
        let page = h.check("pages.pulls", async { get(&client, &one).await }).await;
        page.assert_status(200);
        page.page().assert_exists("#merge-box");
        let files = format!("/{}/reference/pulls/{first}/files", h.owner);
        let page = h.check("pages.pulls", async { get(&client, &files).await }).await;
        page.assert_status(200);
        page.page().assert_exists("#pull-tabs");
    }
    h.server.shutdown().await;
}
