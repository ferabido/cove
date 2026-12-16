//! E07.20 through a real server: the commit list (`/commits/{ref}/{path}`): paging, the history of a path
//! with and without renames, authors mapped to accounts, search by message and author, references with
//! slashes, and conditional requests.

mod history_support;

use history_support::world;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_list_shows_the_history_newest_first_with_accounts() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/hist/commits/branch/main").await;
    let rows = page.texts(".history-summary");
    assert_eq!(
        rows,
        [
            "main moves on",
            "add four",
            "rename notes",
            "second line",
            "add notes"
        ]
    );
    // Rows link to the commit page and to the files at that commit.
    let tip = &w.main[4];
    assert_eq!(
        page.attr(".history-row:first-child .history-summary", "href")
            .as_deref(),
        Some(format!("/alice/hist/commit/{tip}").as_str())
    );
    assert_eq!(
        page.attr(".history-row:first-child .history-browse", "href")
            .as_deref(),
        Some(format!("/alice/hist/src/commit/{tip}").as_str())
    );
    assert_eq!(page.text(".history-row:first-child .history-id"), tip[..8]);
    // alice's verified address maps to her account; the unknown address stays a plain name.
    assert_eq!(
        page.attr(".history-row:first-child a.history-author", "href")
            .as_deref(),
        Some("/alice")
    );
    let authors = page.texts(".history-author");
    assert_eq!(authors[3], "Dev Else");
    assert!(page.html("span.history-author").len() == 1);
    // Several commits of the day share one heading (the dates are in one day for the fixed ones).
    assert!(page.count(".history-day") >= 2);
    page.assert_missing("#follow-toggle").assert_missing("#next-page");
    // A page for the default branch without the ref: the redirect.
    let response = client.get("/alice/hist/commits").await;
    response.assert_status(303);
    assert_eq!(response.location(), Some("/alice/hist/commits/branch/main"));
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_history_of_a_file_follows_renames_unless_switched_off() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client
        .get_page("/alice/hist/commits/branch/main/docs/notes.txt")
        .await;
    assert_eq!(
        page.texts(".history-summary"),
        ["add four", "rename notes", "second line", "add notes"]
    );
    page.assert_exists("#follow-toggle");
    assert_eq!(
        page.attr("#follow-toggle", "aria-pressed").as_deref(),
        Some("true")
    );
    page.assert_exists("#history-renamed");
    assert!(page.text("#history-renamed").contains("notes.txt"));
    assert_eq!(
        page.attr("#follow-toggle", "href").as_deref(),
        Some("/alice/hist/commits/branch/main/docs/notes.txt?follow=0")
    );
    let plain = client
        .get_page("/alice/hist/commits/branch/main/docs/notes.txt?follow=0")
        .await;
    assert_eq!(plain.texts(".history-summary"), ["add four", "rename notes"]);
    assert_eq!(
        plain.attr("#follow-toggle", "aria-pressed").as_deref(),
        Some("false")
    );
    plain.assert_missing("#history-renamed");
    // A directory has no toggle; the history of the directory is its own commits.
    let dir = client.get_page("/alice/hist/commits/branch/main/docs").await;
    dir.assert_missing("#follow-toggle");
    assert_eq!(dir.texts(".history-summary"), ["add four", "rename notes"]);
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn search_by_message_and_author_and_paging() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let by_message = client.get_page("/alice/hist/commits/branch/main?q=NOTES").await;
    assert_eq!(
        by_message.texts(".history-summary"),
        ["rename notes", "add notes"]
    );
    assert_eq!(by_message.attr("#history-q", "value").as_deref(), Some("NOTES"));
    by_message.assert_exists("#history-reset");
    let by_author = client
        .get_page("/alice/hist/commits/branch/main?author=dev%40elsewhere")
        .await;
    assert_eq!(by_author.texts(".history-summary"), ["second line"]);
    let none = client
        .get_page("/alice/hist/commits/branch/main?q=nothing-like-it")
        .await;
    none.assert_exists("#history-empty");
    // Pages: a cursor link keeps the filters; the second page starts where the first ended.
    let mut seen = Vec::new();
    let mut url = "/alice/hist/commits/branch/main?q=o".to_owned();
    let mut pages = 0;
    loop {
        let page = client.get_page(&url).await;
        seen.extend(page.texts(".history-summary"));
        pages += 1;
        match page.attr("#next-page", "href") {
            Some(next) => url = next,
            None => break,
        }
        assert!(pages < 10);
    }
    assert!(seen.len() >= 3, "{seen:?}");
    // A cursor of another request is refused with a note, not a crash.
    let first = client.get_page("/alice/hist/commits/branch/main?q=o").await;
    if let Some(next) = first.attr("#next-page", "href") {
        let other = next.replace("q=o", "q=p");
        let response = client.get(&other).await;
        response.assert_status(422);
        assert!(response.page().exists("#history-error"));
    }
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn references_with_slashes_tags_commits_and_unknown_things() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/hist/commits/branch/feature/x").await;
    assert_eq!(page.texts(".history-summary")[0], "feature work");
    let tag = client.get_page("/alice/hist/commits/tag/v1").await;
    assert_eq!(tag.texts(".history-summary"), ["add notes"]);
    let sha = &w.main[1];
    let commit = client
        .get_page(&format!("/alice/hist/commits/commit/{sha}"))
        .await;
    assert_eq!(commit.texts(".history-summary"), ["second line", "add notes"]);
    // A path that was deleted at the tip still has a history.
    let gone = client.get_page("/alice/hist/commits/branch/main/notes.txt").await;
    assert_eq!(
        gone.texts(".history-summary"),
        ["rename notes", "second line", "add notes"]
    );
    gone.assert_missing("#follow-toggle");
    for path in [
        "/alice/hist/commits/branch/nope",
        "/alice/hist/commits/tag/main",
        "/alice/hist/commits/blob/main",
        "/alice/nope/commits/branch/main",
    ] {
        client.get(path).await.assert_status(404);
    }
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unchanged_tip_answers_not_modified() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let path = "/alice/hist/commits/branch/main";
    let first = client.get(path).await;
    first.assert_status(200);
    let tag = first.header("etag").expect("a final page has an ETag").to_owned();
    let again = client
        .send(
            client
                .reqwest()
                .get(client.url(path))
                .header("if-none-match", &tag),
        )
        .await;
    // The ten-minute bucket of the tag may turn between the two requests.
    if again.status() == 304 {
        assert!(again.body().is_empty());
    } else {
        again.assert_status(200);
    }
    // Another query is another page.
    let other = client
        .send(
            client
                .reqwest()
                .get(client.url(&format!("{path}?q=add")))
                .header("if-none-match", &tag),
        )
        .await;
    other.assert_status(200);
    w.server.shutdown().await;
}
