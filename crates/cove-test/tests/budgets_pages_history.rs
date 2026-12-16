//! Budgets of the history pages (E07.20, E07.25, E07.26) over HTTP on the reference repository of the
//! selected profile (docs/dev/budgets.md): server time, store queries and response size. The limits are
//! `pages.commits`, `pages.branches` and `pages.blame` in `crates/cove-test/budgets.toml`.

use cove_core::Actor;
use cove_core::users::{self, CreateUser};
use cove_test::budget::BudgetHarness;
use cove_test::{TestClient, TestResponse};

/// A request measured as the budget wants it: the response and its size.
async fn get(client: &TestClient, path: &str) -> (TestResponse, u64) {
    let response = client.get(path).await;
    let bytes = response.body().len() as u64;
    (response, bytes)
}

/// Without an administrator every page leads to the setup.
async fn set_up(h: &BudgetHarness) {
    users::bootstrap_admin(
        h.server.services(),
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_commits() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    set_up(&h).await;
    let client = h.server.client();
    let m = &h.reference.manifest;
    let base = format!("/{}/reference/commits/branch/main", h.owner);

    // The first page of the branch, and the second through the cursor it offers.
    let first = h
        .check("pages.commits", async { get(&client, &base).await })
        .await;
    first.assert_status(200);
    let page = first.page();
    assert_eq!(page.count(".history-row"), 30);
    let next = page.attr("#next-page", "href").expect("a second page");
    assert!(next.contains("cursor="), "{next}");
    let second = h
        .check("pages.commits", async { get(&client, &next).await })
        .await;
    second.assert_status(200);
    let page2 = second.page();
    assert_eq!(page2.count(".history-row"), 30);
    let ids: Vec<String> = page
        .html(".history-row")
        .iter()
        .chain(page2.html(".history-row").iter())
        .filter_map(|row| {
            row.split("data-commit=\"")
                .nth(1)?
                .split('"')
                .next()
                .map(str::to_owned)
        })
        .collect();
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(ids.len(), 60);
    assert_eq!(unique.len(), 60, "no commit twice across the pages");

    // The history of the hot file (a long history of one path).
    let hot = format!("{base}/{}", m.hot_file);
    let hot_page = h.check("pages.commits", async { get(&client, &hot).await }).await;
    hot_page.assert_status(200);
    assert_eq!(hot_page.page().count(".history-row"), 30);

    // A renamed file follows its rename; without the toggle the history stops at it.
    let renamed = format!("{base}/{}", m.rename.1);
    let followed = h
        .check("pages.commits", async { get(&client, &renamed).await })
        .await;
    followed.assert_status(200);
    let plain = client.get(&format!("{renamed}?follow=0")).await;
    plain.assert_status(200);
    assert!(
        followed.page().count(".history-row") >= plain.page().count(".history-row"),
        "following never shows less"
    );

    // Search by message (case-insensitive: it also finds the files called `renamed-..`).
    let search = format!("{base}?q=Rename");
    let found = h
        .check("pages.commits", async { get(&client, &search).await })
        .await;
    found.assert_status(200);
    let rows = found.page().texts(".history-summary");
    assert!(
        !rows.is_empty() && rows.iter().all(|r| r.to_lowercase().contains("rename")),
        "{rows:?}"
    );

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_branches() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    set_up(&h).await;
    // 1,000 more branches, each at another commit of `main`, so every page needs its own walk.
    let dir = h.server.repo_dir(h.repo.id);
    let commits = h.git.run(&dir, ["rev-list", "--max-count=1000", "main"]);
    let mut commands = String::new();
    for (n, id) in commits.lines().enumerate() {
        commands.push_str(&format!("create refs/heads/bulk/{n:04} {id}\n"));
    }
    h.git
        .command(&dir)
        .args(["update-ref", "--stdin"])
        .stdin(commands.into_bytes())
        .run();
    let client = h.server.client();
    let base = format!("/{}/reference", h.owner);

    // The first page: the default branch on top, 50 branches (all stale: the history is old).
    let first = h
        .check("pages.branches", async {
            get(&client, &format!("{base}/branches")).await
        })
        .await;
    first.assert_status(200);
    let page = first.page();
    page.assert_exists("#default-branch");
    assert_eq!(page.count("#stale-branches .ref-row"), 50);
    assert_eq!(
        page.text("#stale-branches .ref-row:first-child .ref-row-name"),
        "bulk/0000"
    );
    assert!(page.exists("#stale-branches .ref-row-divergence"));
    // A deep page through the cursor, and the one after it.
    let mut url = page.attr("#next-page", "href").expect("more pages");
    for _ in 0..9 {
        let next = h
            .check("pages.branches", async { get(&client, &url).await })
            .await;
        next.assert_status(200);
        let next_page = next.page();
        assert_eq!(next_page.count(".ref-row"), 50);
        url = next_page.attr("#next-page", "href").expect("more pages");
    }
    // Search for a handful, and the tags page.
    let found = h
        .check("pages.branches", async {
            get(&client, &format!("{base}/branches?q=bulk/009")).await
        })
        .await;
    found.assert_status(200);
    assert_eq!(found.page().count(".ref-row"), 10);
    let tags = h
        .check("pages.branches", async {
            get(&client, &format!("{base}/tags")).await
        })
        .await;
    tags.assert_status(200);
    assert_eq!(tags.page().count(".ref-row"), h.reference.manifest.tags.len());

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pages_blame() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    set_up(&h).await;
    let client = h.server.client();
    let m = &h.reference.manifest;
    // The hot file has the longest history of one path: the blame walks all of it. The whole streamed page
    // (first window and the rest) is measured.
    let url = format!("/{}/reference/blame/branch/main/{}", h.owner, m.hot_file);
    let page = h.check("pages.blame", async { get(&client, &url).await }).await;
    page.assert_status(200);
    let page = page.page();
    assert!(page.count(".blame-row") > 0);
    assert!(page.count(".blame-info") > 0);
    // A deep window of the same file through `from`.
    let deep = h
        .check("pages.blame", async {
            get(&client, &format!("{url}?from=3")).await
        })
        .await;
    deep.assert_status(200);

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}
