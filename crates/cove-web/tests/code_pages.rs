//! E07.15 through a real server: the repository home and the tree view (references with slashes, tags,
//! commits, symbolic links and submodules, the README, the last commit per entry, the deferred fragment) and
//! conditional requests (E24.8).

mod code_support;

use code_support::world;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_home_page_lists_the_default_branch_with_commits_and_readme() {
    let Some(w) = world(None).await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/demo").await;
    page.assert_exists("#ref-switcher").assert_exists("#commit-bar");
    page.assert_text("#ref-button", "main");
    page.assert_text("#repo-description", "A demo");
    page.assert_text("#commit-bar", "links and a submodule");
    // Directories first, then the files.
    let names = page.texts(".tree-name");
    assert_eq!(names[..3], ["a b", "docs", "src"], "{names:?}");
    // The listing is complete: every entry has its commit and nothing is deferred.
    page.assert_missing("#tree-list[data-defer]")
        .assert_missing("#tree-pending");
    assert_eq!(page.count(".tree-row"), page.count(".tree-commit a"));
    assert_eq!(page.text(".tree-row:first-child .tree-commit"), "first commit");
    // A directory links to its page, a file to the file view.
    assert_eq!(
        page.attr(".tree-dir a", "href").as_deref(),
        Some("/alice/demo/src/branch/main/a%20b")
    );
    // The symbolic link and the submodule are shown as such.
    page.assert_text(".tree-symlink .tree-note", "symbolic link");
    let vendor = client.get_page("/alice/demo/src/branch/main/vendor").await;
    vendor.assert_text(".tree-submodule .tree-note", "submodule @");
    vendor.assert_missing(".tree-submodule .tree-name a");
    // The README, with relative links and images pointing into this reference.
    page.assert_exists("#readme .markdown");
    assert_eq!(
        page.attr("#readme a[href*='guide']", "href").as_deref(),
        Some("/alice/demo/src/branch/main/docs/guide.md")
    );
    assert_eq!(
        page.attr("#readme img", "src").as_deref(),
        Some("/alice/demo/raw/branch/main/img/logo.png")
    );
    // The clone widget: both URLs, copy buttons that only JavaScript shows.
    let http = page.attr("#clone-http", "value").unwrap();
    assert!(http.ends_with("/alice/demo.git"), "{http}");
    page.assert_exists("#clone-ssh");
    page.assert_exists("button[data-copy=clone-http][hidden]");
    // The tabs lead here.
    assert_eq!(
        page.attr(".tab[aria-current=page]", "href").as_deref(),
        Some("/alice/demo")
    );
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn references_with_slashes_tags_and_commits() {
    let Some(w) = world(None).await else { return };
    let client = w.server.client();
    // The longest matching reference wins: `feature/alpha/one` and not a path below `feature`.
    let page = client.get_page("/alice/demo/src/branch/feature/alpha/one").await;
    page.assert_text("#ref-button", "feature/alpha/one");
    assert!(page.texts(".tree-name").iter().any(|n| n == "feature.txt"));
    let sub = client
        .get_page("/alice/demo/src/branch/feature/alpha/one/src")
        .await;
    sub.assert_text("#ref-button", "feature/alpha/one");
    assert_eq!(sub.texts(".tree-name"), ["lib.rs", "main.rs"]);
    // The breadcrumb names the path; the last step is the page.
    sub.assert_text("#breadcrumb strong", "src");
    assert_eq!(
        sub.attr("#breadcrumb a", "href").as_deref(),
        Some("/alice/demo/src/branch/feature/alpha/one")
    );
    // A tag, a tag with a slash, a commit (also by a short id).
    client
        .get_page("/alice/demo/src/tag/v1/src")
        .await
        .assert_text("#ref-button", "v1");
    let slash = client.get_page("/alice/demo/src/tag/release/1.0/docs").await;
    slash.assert_text("#ref-button", "release/1.0");
    assert_eq!(slash.texts(".tree-name"), ["guide.md"]);
    let commit = client
        .get_page(&format!("/alice/demo/src/commit/{}/src", w.tip))
        .await;
    commit.assert_text("#ref-button", &w.tip[..8]);
    let short = client
        .get_page(&format!("/alice/demo/src/commit/{}", &w.tip[..10]))
        .await;
    short.assert_exists("#tree");
    // A directory with a space.
    let spaced = client.get_page("/alice/demo/src/branch/main/a%20b").await;
    assert_eq!(spaced.texts(".tree-name"), ["space.txt"]);
    // Unknown things are a plain 404: reference, path, a branch under `tag`, a bad kind, a short id.
    for path in [
        "/alice/demo/src/branch/nope",
        "/alice/demo/src/branch/main/nope",
        "/alice/demo/src/tag/main",
        "/alice/demo/src/branch/v1",
        "/alice/demo/src/blob/main",
        "/alice/demo/src/commit/zzzz",
        "/alice/demo/src/commit/abc",
        "/alice/demo/src/branch//main",
        "/alice/nope",
    ] {
        client.get(path).await.assert_status(404);
    }
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_that_is_a_file_goes_to_the_file_view() {
    let Some(w) = world(None).await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/demo/src/branch/main/src/main.rs").await;
    page.assert_exists("#file-view").assert_missing("#tree");
    page.assert_exists("#ref-switcher");
    // A symbolic link and a submodule are not directories either.
    client
        .get_page("/alice/demo/src/branch/main/link-to-readme")
        .await
        .assert_exists("#file-view");
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_repositories_are_not_found_for_outsiders() {
    let Some(w) = world(None).await else { return };
    let client = w.server.client();
    for path in [
        "/alice/secret",
        "/alice/secret/src/branch/main",
        "/alice/secret/-/refs",
        "/alice/secret/-/last-commits?kind=branch&ref=main",
    ] {
        let response = client.get(path).await;
        assert!(
            matches!(response.status(), 303 | 404),
            "{path}: {}",
            response.status()
        );
    }
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_last_commits_are_deferred_when_the_cache_cannot_answer_in_time() {
    // No time for a walk: the page has the entries only and a deferred fragment.
    let Some(w) = world(Some(0)).await else {
        return;
    };
    let client = w.server.client();
    let page = client.get_page("/alice/demo/src/branch/main").await;
    let url = page
        .attr("#tree-list", "data-defer")
        .expect("a deferred fragment");
    assert!(url.starts_with("/alice/demo/-/last-commits?"), "{url}");
    assert_eq!(
        page.attr("#tree-pending a", "href").as_deref(),
        Some(url.as_str())
    );
    assert!(page.count(".tree-row") > 0);
    // An incomplete page is not final: no ETag.
    let response = client.get("/alice/demo/src/branch/main").await;
    assert!(response.header("etag").is_none());
    // The fragment (also a plain link) has the commits once the job has run.
    let mut complete = false;
    for _ in 0..40 {
        let fragment = client.get_page(&url).await;
        fragment.assert_exists("#tree-list");
        if fragment.count(".tree-commit a") == fragment.count(".tree-row") {
            complete = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(complete, "the fragment never had every last commit");
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unchanged_tip_answers_304() {
    let Some(w) = world(None).await else { return };
    let client = w.server.client();
    for path in [
        "/alice/demo",
        "/alice/demo/src/branch/main/src",
        "/alice/demo/src/branch/main/Makefile",
    ] {
        let first = client.get(path).await;
        first.assert_status(200);
        let tag = first.header("etag").expect("an ETag").to_owned();
        assert_eq!(first.header("cache-control"), Some("private, no-cache"));
        assert!(first.header("vary").is_some_and(|v| v.contains("Cookie")));
        let again = client
            .send(
                client
                    .reqwest()
                    .get(client.url(path))
                    .header("if-none-match", &tag),
            )
            .await;
        // The bucket of the relative times may turn between the requests: then the tag differs, once.
        if again.status() == 200 {
            let tag = again.header("etag").unwrap().to_owned();
            let third = client
                .send(
                    client
                        .reqwest()
                        .get(client.url(path))
                        .header("if-none-match", &tag),
                )
                .await;
            third.assert_status(304);
        } else {
            again.assert_status(304);
            assert!(again.body().is_empty());
        }
        // Another path, another tag.
        let other = client
            .send(
                client
                    .reqwest()
                    .get(client.url("/alice/demo/src/branch/feature/alpha/one"))
                    .header("if-none-match", &tag),
            )
            .await;
        other.assert_status(200);
    }
    w.server.shutdown().await;
}
