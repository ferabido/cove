//! E07.27: the compare view: three and two dots, reference names with slashes, identical tips, unrelated
//! histories, the pickers and their redirect, unknown references, private repositories and the conditional request.

mod code_files_support;

use code_files_support::{Work, admin, create_repo, token, user};
use cove_core::repos::Visibility;
use cove_test::{GitClient, TestServer};

struct World {
    server: TestServer,
    root: String,
    main_tip: String,
    feature_tip: String,
    feature_first: String,
}

async fn world() -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    let token = token(ctx, "alice").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    create_repo(ctx, "alice", "secret", Visibility::Private).await;
    let mut out = None;
    for name in ["site", "secret"] {
        let work = Work::new(&git, &server, &token, "alice", name);
        let root = work.commit("root", &[("a.txt", b"a\n")]);
        work.git(&["tag", "rel/1.0"]);
        work.git(&["checkout", "-q", "-b", "feature/x/y"]);
        let feature_first = work.commit("feature one", &[("b.txt", b"b\n")]);
        let feature_tip = work.commit("feature two", &[("b.txt", b"b2\n"), ("c.txt", b"c\n")]);
        work.git(&["checkout", "-q", "main"]);
        let main_tip = work.commit("main moves on", &[("m.txt", b"m\n")]);
        // A history of its own.
        work.git(&["checkout", "-q", "--orphan", "orphan"]);
        work.git(&["rm", "-rf", "-q", "."]);
        work.commit("orphan root", &[("o.txt", b"o\n")]);
        work.git(&["checkout", "-q", "main"]);
        work.push(&["main", "feature/x/y", "orphan", "--tags"]);
        out = Some((root, main_tip, feature_tip, feature_first));
    }
    let (root, main_tip, feature_tip, feature_first) = out?;
    Some(World {
        server,
        root,
        main_tip,
        feature_tip,
        feature_first,
    })
}

fn names(page: &cove_test::Page) -> Vec<String> {
    page.texts(".diff-file .diff-path")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_dots_show_what_the_head_did_since_the_merge_base() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    // A reference name with slashes on the right of the dots.
    let page = client.get_page("/alice/site/compare/main...feature/x/y").await;
    assert_eq!(page.text("#compare-ahead"), "2 commits ahead");
    assert_eq!(page.text("#compare-behind"), "1 commit behind");
    let mut files = names(&page);
    files.sort();
    assert_eq!(
        files,
        vec!["b.txt", "c.txt"],
        "main's own change is not part of it"
    );
    assert_eq!(page.count("#compare-commits tr"), 2);
    assert_eq!(
        page.attr("#compare-commits tr a", "href").unwrap(),
        format!("/alice/site/commit/{}", w.feature_tip)
    );
    assert!(page.text("#compare-summary").contains(&w.root[..8]));
    // The form is filled in and the pickers suggest branches and tags (also those with slashes).
    assert_eq!(page.attr("#compare-base", "value").unwrap(), "main");
    assert_eq!(page.attr("#compare-head", "value").unwrap(), "feature/x/y");
    let options = page.html("#compare-refs option");
    assert!(options.iter().any(|o| o.contains("feature/x/y")));
    assert!(options.iter().any(|o| o.contains("rel/1.0")));
    // The diff component is the same as on the commit page.
    page.assert_exists("#diff-tree").assert_exists("#view-split");
    assert_eq!(
        page.attr("#view-split", "href").unwrap(),
        "/alice/site/compare/main...feature/x/y?view=split"
    );
    assert_eq!(
        page.attr("#compare-other-mode", "href").unwrap(),
        "/alice/site/compare/main..feature/x/y"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_dots_compare_the_trees_and_names_may_have_slashes_on_both_sides() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/site/compare/main..feature/x/y").await;
    let mut files = names(&page);
    files.sort();
    // main has m.txt that the feature branch lacks.
    assert_eq!(files, vec!["b.txt", "c.txt", "m.txt"]);
    // Slashes on the left too, and tags and commit ids as names.
    let reverse = client.get_page("/alice/site/compare/feature/x/y...rel/1.0").await;
    assert_eq!(reverse.text("#compare-behind"), "2 commits behind");
    reverse.assert_exists("#compare-no-commits");
    let by_id = client
        .get_page(&format!(
            "/alice/site/compare/{}...{}",
            &w.feature_first[..8],
            w.feature_tip
        ))
        .await;
    assert_eq!(by_id.text("#compare-ahead"), "1 commit ahead");
    assert_eq!(names(&by_id).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identical_tips_and_unrelated_histories() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let same = client.get_page("/alice/site/compare/main...main").await;
    same.assert_exists("#compare-same")
        .assert_missing("#diff")
        .assert_missing("#compare-summary");
    // A tag and a branch at the same commit are identical too.
    let same_commit = client
        .get_page(&format!("/alice/site/compare/{}...{}", w.main_tip, "main"))
        .await;
    same_commit.assert_exists("#compare-same");

    let unrelated = client.get_page("/alice/site/compare/main...orphan").await;
    unrelated
        .assert_exists("#compare-unrelated")
        .assert_missing("#diff");
    let link = unrelated.attr("#compare-two-dot", "href").unwrap();
    assert_eq!(link, "/alice/site/compare/main..orphan");
    // The trees can still be compared.
    let trees = client.get_page(&link).await;
    assert!(names(&trees).contains(&"o.txt".to_owned()));
    assert!(trees.exists("#compare-summary"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_picker_form_redirects_to_the_canonical_url() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let go = |query: &str| format!("/alice/site/compare?{query}");
    let three = client.get(&go("base=main&head=feature%2Fx%2Fy&mode=three")).await;
    three.assert_status(303);
    assert_eq!(
        three.location().unwrap(),
        "/alice/site/compare/main...feature/x/y"
    );
    let two = client.get(&go("base=main&head=feature%2Fx%2Fy&mode=two")).await;
    assert_eq!(two.location().unwrap(), "/alice/site/compare/main..feature/x/y");
    // Without names: the form, with the default branch as the base.
    let form = client.get_page("/alice/site/compare").await;
    assert_eq!(form.attr("#compare-base", "value").unwrap(), "main");
    form.assert_missing("#compare-summary");
    // A name with `..` is not a name.
    assert_eq!(client.get(&go("base=a..b&head=main")).await.status(), 200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_names_private_repositories_and_the_conditional_request() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    for path in [
        "/alice/site/compare/main...nope",
        "/alice/site/compare/nope...main",
        "/alice/site/compare/main",
        "/alice/site/compare/main....x",
        "/alice/secret/compare/main...feature/x/y",
    ] {
        assert_eq!(client.get(path).await.status(), 404, "{path}");
    }
    let path = "/alice/site/compare/main...feature/x/y";
    let first = client.get(path).await;
    let mut tag = first.header("etag").expect("an ETag").to_owned();
    // The language statistics (a job after the push) and the ten-minute bucket are part of the tag, so it may
    // turn between two requests; once each at most.
    for _ in 0..3 {
        let again = client
            .send(
                client
                    .reqwest()
                    .get(client.url(path))
                    .header("if-none-match", &tag),
            )
            .await;
        if again.status() == 304 {
            return;
        }
        again.assert_status(200);
        tag = again.header("etag").expect("an ETag").to_owned();
    }
    panic!("no 304 for the current ETag");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn german_texts() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let response = client
        .send(
            client
                .reqwest()
                .get(client.url("/alice/site/compare/main...feature/x/y"))
                .header("accept-language", "de"),
        )
        .await;
    let page = response.page();
    assert_eq!(page.text("#compare-ahead"), "2 Commits voraus");
    assert_eq!(page.text("#compare-behind"), "1 Commit zurück");
}
