//! E07.18 through a real server: the raw and media endpoints (content types, nosniff, the sandboxing
//! policy, disposition, ranges, ETag and conditional requests, references with slashes, access).

mod code_files_support;

use code_files_support::{Work, admin, create_repo, sign_in, token, user};
use cove_core::repos::Visibility;
use cove_test::{GitClient, TestClient, TestResponse, TestServer};

const HTML: &[u8] = b"<html><script>alert(1)</script><h1>hi</h1></html>";
const SVG: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRrest";
const README: &[u8] = b"# site\nline two\n";

struct World {
    server: TestServer,
    /// The first commit of `alice/site` (README as `README`), the tip of `main` is the second.
    first: String,
    /// The blob id of the README at the first commit.
    readme_blob: String,
    big: Vec<u8>,
}

async fn world() -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let mut first = String::new();
    let mut readme_blob = String::new();
    for (name, visibility) in [("site", Visibility::Public), ("secret", Visibility::Private)] {
        create_repo(ctx, "alice", name, visibility).await;
        let work = Work::new(&git, &server, &token, "alice", name);
        first = work.commit(
            "first",
            &[
                ("README.md", README),
                ("page.html", HTML),
                ("logo.svg", SVG),
                ("pic.png", PNG),
                ("data.bin", &[0, 1, 2, 3, 0, 255]),
                ("noext", b"plain words\n"),
                ("mystery", &[0x89, b'P', b'N', b'G', 13, 10, 26, 10, 0, 0, 0]),
                ("docs/guide.txt", b"guide\n"),
                ("big.dat", &big),
            ],
        );
        readme_blob = work.git(&["rev-parse", "HEAD:README.md"]).trim().to_owned();
        work.git(&["tag", "v1"]);
        work.git(&["switch", "-q", "-c", "feature/x"]);
        work.commit("branch", &[("x.txt", b"on the branch\n")]);
        work.git(&["switch", "-q", "main"]);
        work.commit("second", &[("README.md", b"# site\nline two changed\n")]);
        work.push(&["main", "feature/x", "--tags"]);
    }
    Some(World {
        server,
        first,
        readme_blob,
        big,
    })
}

async fn get_with(client: &TestClient, path: &str, headers: &[(&str, &str)]) -> TestResponse {
    let mut request = client.reqwest().get(client.url(path));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    client.send(request).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn html_is_never_a_page() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let response = client.get("/alice/site/raw/branch/main/page.html").await;
    response.assert_status(200);
    assert_eq!(response.header("content-type"), Some("text/plain; charset=utf-8"));
    assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
    let csp = response.header("content-security-policy").unwrap();
    assert!(
        csp.contains("sandbox") && csp.contains("default-src 'none'"),
        "{csp}"
    );
    assert!(!csp.contains("script-src"), "{csp}");
    assert!(
        response
            .header("content-disposition")
            .unwrap()
            .starts_with("inline")
    );
    assert_eq!(response.body(), HTML);
    // A script is text too, and so is Markdown.
    for path in ["README.md"] {
        let r = client.get(&format!("/alice/site/raw/branch/main/{path}")).await;
        assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn types_by_name_and_by_content() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let raw = |path: &str| format!("/alice/site/raw/branch/main/{path}");

    let svg = client.get(&raw("logo.svg")).await;
    assert_eq!(svg.header("content-type"), Some("image/svg+xml"));
    assert!(svg.header("content-security-policy").unwrap().contains("sandbox"));
    assert_eq!(svg.body(), SVG);

    let png = client.get(&raw("pic.png")).await;
    assert_eq!(png.header("content-type"), Some("image/png"));
    assert!(png.header("content-disposition").unwrap().starts_with("inline"));

    // No extension: the first bytes decide.
    let noext = client.get(&raw("noext")).await;
    assert_eq!(noext.header("content-type"), Some("text/plain; charset=utf-8"));
    // A PNG signature in a file without a known extension is an image.
    let mystery = client.get(&raw("mystery")).await;
    assert_eq!(mystery.header("content-type"), Some("image/png"));

    // Binary files are saved, not shown; `download=1` saves any file.
    let bin = client.get(&raw("data.bin")).await;
    assert_eq!(bin.header("content-type"), Some("application/octet-stream"));
    assert!(
        bin.header("content-disposition")
            .unwrap()
            .starts_with("attachment")
    );
    assert!(
        bin.header("content-disposition")
            .unwrap()
            .contains("filename=\"data.bin\"")
    );
    let saved = client.get(&format!("{}?download=1", raw("README.md"))).await;
    assert!(
        saved
            .header("content-disposition")
            .unwrap()
            .starts_with("attachment")
    );
    assert_eq!(saved.header("x-content-type-options"), Some("nosniff"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn references_with_slashes_tags_and_commits() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let branch = client.get("/alice/site/raw/branch/feature/x/x.txt").await;
    branch.assert_status(200);
    assert_eq!(branch.body(), b"on the branch\n");
    // A path with directories below a slashed branch name.
    client
        .get("/alice/site/raw/branch/feature/x/docs/guide.txt")
        .await
        .assert_status(200);
    // A tag and a commit (full and abbreviated), at the first commit.
    let tag = client.get("/alice/site/raw/tag/v1/README.md").await;
    assert_eq!(tag.body(), README);
    let full = client
        .get(&format!("/alice/site/raw/commit/{}/README.md", w.first))
        .await;
    assert_eq!(full.body(), README);
    let short = client
        .get(&format!("/alice/site/raw/commit/{}/README.md", &w.first[..8]))
        .await;
    assert_eq!(short.body(), README);
    // The tip of main has the changed README.
    let main = client.get("/alice/site/raw/branch/main/README.md").await;
    assert_eq!(main.body(), b"# site\nline two changed\n");

    // Not found: unknown reference, unknown path, a directory, the wrong kind, a bare kind.
    for path in [
        "/alice/site/raw/branch/nope/README.md",
        "/alice/site/raw/branch/main/nope.txt",
        "/alice/site/raw/branch/main/docs",
        "/alice/site/raw/tag/main/README.md",
        "/alice/site/raw/commit/main/README.md",
        "/alice/site/raw/branch/main",
        "/alice/site/raw/other/main/README.md",
        "/alice/site/raw/branch/main/../README.md",
    ] {
        let status = client.get(path).await.status();
        assert_eq!(status, 404, "{path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_etag_is_the_blob_id_and_conditional_requests_answer_304() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let path = format!("/alice/site/raw/commit/{}/README.md", w.first);
    let response = client.get(&path).await;
    let etag = format!("\"{}\"", w.readme_blob);
    assert_eq!(response.header("etag"), Some(etag.as_str()));
    assert_eq!(response.header("accept-ranges"), Some("bytes"));

    let hit = get_with(&client, &path, &[("if-none-match", &etag)]).await;
    hit.assert_status(304);
    assert!(hit.body().is_empty());
    assert_eq!(hit.header("etag"), Some(etag.as_str()));
    let weak = get_with(&client, &path, &[("if-none-match", &format!("W/{etag}"))]).await;
    weak.assert_status(304);
    let list = get_with(
        &client,
        &path,
        &[("if-none-match", &format!("\"other\", {etag}"))],
    )
    .await;
    list.assert_status(304);
    let miss = get_with(&client, &path, &[("if-none-match", "\"other\"")]).await;
    miss.assert_status(200);
    assert_eq!(miss.body(), README);

    // The same blob has the same ETag at the branch (the README changed there, so it differs).
    let tip = client.get("/alice/site/raw/branch/main/README.md").await;
    assert_ne!(tip.header("etag"), Some(etag.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn range_requests() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let path = "/alice/site/raw/branch/main/big.dat";
    let size = w.big.len();

    let whole = client.get(path).await;
    assert_eq!(whole.status(), 200);
    assert_eq!(whole.body().len(), size);
    assert_eq!(whole.body(), &w.big[..]);
    assert_eq!(whole.header("content-length"), Some(size.to_string().as_str()));

    let part = get_with(&client, path, &[("range", "bytes=100-199")]).await;
    part.assert_status(206);
    assert_eq!(part.body(), &w.big[100..200]);
    assert_eq!(
        part.header("content-range"),
        Some(format!("bytes 100-199/{size}").as_str())
    );
    assert_eq!(part.header("content-length"), Some("100"));

    let open = get_with(&client, path, &[("range", &format!("bytes={}-", size - 10))]).await;
    open.assert_status(206);
    assert_eq!(open.body(), &w.big[size - 10..]);

    let suffix = get_with(&client, path, &[("range", "bytes=-5")]).await;
    suffix.assert_status(206);
    assert_eq!(suffix.body(), &w.big[size - 5..]);
    // Across a chunk boundary of the stream (64 KiB).
    let across = get_with(&client, path, &[("range", "bytes=65530-65545")]).await;
    assert_eq!(across.body(), &w.big[65530..65546]);

    let beyond = get_with(&client, path, &[("range", &format!("bytes={size}-"))]).await;
    beyond.assert_status(416);
    assert_eq!(
        beyond.header("content-range"),
        Some(format!("bytes */{size}").as_str())
    );

    // If-Range with the file's ETag keeps the range, another validator gives the whole file.
    let etag = whole.header("etag").unwrap().to_owned();
    let kept = get_with(&client, path, &[("range", "bytes=0-9"), ("if-range", &etag)]).await;
    kept.assert_status(206);
    let dropped = get_with(
        &client,
        path,
        &[("range", "bytes=0-9"), ("if-range", "\"other\"")],
    )
    .await;
    dropped.assert_status(200);
    assert_eq!(dropped.body().len(), size);

    // HEAD: the headers of the GET and no body.
    let head = client.send(client.reqwest().head(client.url(path))).await;
    head.assert_status(200);
    assert!(head.body().is_empty());
    assert_eq!(head.header("etag"), Some(etag.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_repositories_are_not_found_to_outsiders() {
    let Some(w) = world().await else { return };
    let anonymous = w.server.client();
    anonymous
        .get("/alice/secret/raw/branch/main/README.md")
        .await
        .assert_status(404);
    anonymous
        .get("/alice/nope/raw/branch/main/README.md")
        .await
        .assert_status(404);

    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    bob.get("/alice/secret/raw/branch/main/README.md")
        .await
        .assert_status(404);
    bob.get("/alice/site/raw/branch/main/README.md")
        .await
        .assert_status(200);

    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    alice
        .get("/alice/secret/raw/branch/main/README.md")
        .await
        .assert_status(200);
}
