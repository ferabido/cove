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
