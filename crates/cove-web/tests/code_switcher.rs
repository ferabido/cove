//! E07.16 through a real server: the ref switcher as a plain form, the clone widget and the page of an empty
//! repository.

mod code_support;

use code_support::world;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_ref_switcher_is_a_plain_form_and_lists_the_default_branch_first() {
    let Some(w) = world(None).await else { return };
    let client = w.server.client();
    // On a code page the panel has the filter form and the links, without JavaScript.
    let page = client
        .get_page("/alice/demo/src/branch/feature/alpha/one/src")
        .await;
    page.assert_exists("#ref-list[data-defer][data-keep-title]");
    page.assert_exists("form#ref-filter[method=get]");
    page.assert_exists("#ref-tab-tags");
    assert_eq!(
        page.attr("#ref-default", "href").as_deref(),
        Some("/alice/demo/src/branch/main/src")
    );
    let action = page.attr("form#ref-filter", "action").unwrap();
    assert_eq!(action, "/alice/demo/-/refs");
    for field in ["kind", "rk", "ref", "path"] {
        page.assert_exists(&format!("form#ref-filter input[name={field}]"));
    }
    // The list: the default branch first, then by name; the current one is marked.
    let list = client
        .get_page("/alice/demo/-/refs?kind=branch&rk=branch&ref=feature%2Falpha%2Fone&path=src")
        .await;
    assert_eq!(list.texts(".ref-name"), ["main", "feature/alpha/one", "release"]);
    list.assert_text("#ref-items .badge", "default");
    assert_eq!(
        list.attr("#ref-items a[aria-current]", "href").as_deref(),
        Some("/alice/demo/src/branch/feature/alpha/one/src")
    );
    assert_eq!(
        list.attr("#ref-items li:first-child a", "href").as_deref(),
        Some("/alice/demo/src/branch/main/src")
    );
    // The filter is a substring of the name; the default branch is left out when it does not match.
    let filtered = client.get_page("/alice/demo/-/refs?kind=branch&q=alpha").await;
    assert_eq!(filtered.texts(".ref-name"), ["feature/alpha/one"]);
    let none = client.get_page("/alice/demo/-/refs?kind=branch&q=zzz").await;
    none.assert_exists("#ref-empty");
    // Tags.
    let tags = client.get_page("/alice/demo/-/refs?kind=tag").await;
    assert_eq!(tags.texts(".ref-name"), ["release/1.0", "v1"]);
    assert_eq!(
        tags.attr("#ref-items li:last-child a", "href").as_deref(),
        Some("/alice/demo/src/tag/v1")
    );
    tags.assert_exists("#ref-tab-tags[aria-current=true]");
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_repository_shows_how_to_push() {
    let Some(w) = world(None).await else { return };
    let client = w.server.client();
    // Anonymous visitors see that nothing is there, and the clone URLs.
    let page = client.get_page("/alice/blank").await;
    page.assert_exists("#empty-repo").assert_missing("#tree");
    page.assert_missing("#push-new");
    page.assert_exists("#clone-http");
    w.server.shutdown().await;
}
