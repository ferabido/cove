//! E07.17 through a real server: the file view (text with line numbers, wrap toggle, permalinks, size
//! limits, previews of media, links, submodules and LFS pointers).

mod code_files_support;

use code_files_support::{Work, admin, create_repo, sign_in, token, user};
use cove_core::repos::Visibility;
use cove_test::{GitClient, TestServer};

const RUST: &[u8] = b"fn main() {\n    println!(\"hi\");\n}\n";
const LFS: &str = "version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n";

struct World {
    server: TestServer,
    first: String,
    tip: String,
}

async fn world() -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    user(ctx, "bob").await;
    let token = token(ctx, "alice").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    create_repo(ctx, "alice", "secret", Visibility::Private).await;
    let mut first = String::new();
    let mut tip = String::new();
    for name in ["site", "secret"] {
        let work = Work::new(&git, &server, &token, "alice", name);
        let many: String = (0..25_000).map(|i| format!("{}\n", i % 10)).collect();
        let huge: Vec<u8> = b"x".repeat(600 * 1024);
        first = work.commit(
            "first",
            &[
                ("src/main.rs", RUST),
                ("notes.txt", b"one\ntwo <b>three</b>\n"),
                ("empty.txt", b""),
                ("a b/ü.txt", b"umlaut\n"),
                ("pic.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
                (
                    "logo.svg",
                    b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>",
                ),
                ("doc.pdf", b"%PDF-1.4\n"),
                ("song.mp3", b"ID3\0\0"),
                ("clip.mp4", b"\0\0\0\x18ftypmp42"),
                ("data.bin", &[0, 1, 2, 3, 0, 255]),
                ("huge.txt", &huge),
                ("many.txt", many.as_bytes()),
                ("model.bin", LFS.as_bytes()),
            ],
        );
        std::os::unix::fs::symlink("../notes.txt", work.dir.join("src/link")).unwrap();
        std::os::unix::fs::symlink("../../outside", work.dir.join("src/out")).unwrap();
        work.git(&["add", "-A"]);
        work.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{first},vendor/lib"),
        ]);
        work.git(&["commit", "-q", "-m", "links"]);
        work.git(&["tag", "v1"]);
        tip = work.commit("second", &[("src/main.rs", b"fn main() {}\n")]);
        work.push(&["main", "--tags"]);
    }
    Some(World { server, first, tip })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_has_line_numbers_wrap_toggle_and_buttons() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client
        .get_page(
            "/alice/site/src/commit/{}/src/main.rs"
                .replace("{}", &w.first)
                .as_str(),
        )
        .await;
    assert_eq!(page.count("#code tr"), 3);
    page.assert_exists("tr#L1").assert_exists("tr#L3");
    assert_eq!(page.attr("tr#L2 a[data-line]", "href").as_deref(), Some("#L2"));
    assert_eq!(page.attr("tr#L2 a[data-line]", "data-line").as_deref(), Some("2"));
    assert!(page.text("tr#L2 code").contains("println!"));
    // Highlighted by the engine.
    assert!(page.count("#code .hl-keyword") >= 1);
    assert_eq!(page.text("#line-count"), "3 lines");
    assert_eq!(page.text("#language"), "rust");
    // On a commit URL the page is its own permalink.
    page.assert_missing("#permalink");
    assert_eq!(
        page.attr("#raw-button", "href").unwrap(),
        format!("/alice/site/raw/commit/{}/src/main.rs", w.first)
    );
    assert_eq!(
        page.attr("#download-button", "href").unwrap(),
        format!("/alice/site/raw/commit/{}/src/main.rs?download=1", w.first)
    );
    page.assert_exists("script[src*='file-lines']");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branch_pages_link_the_permalink_at_the_commit_and_wrap_without_a_script() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/site/src/branch/main/src/main.rs").await;
    assert_eq!(
        page.attr("#permalink", "href").unwrap(),
        format!("/alice/site/src/commit/{}/src/main.rs", w.tip)
    );
    assert_eq!(page.text("#line-count"), "1 line");
    page.assert_missing("#code.wrap");
    assert_eq!(
        page.attr("#wrap-toggle", "href").unwrap(),
        "/alice/site/src/branch/main/src/main.rs?wrap=1"
    );
    assert_eq!(
        page.attr("#wrap-toggle", "aria-pressed").as_deref(),
        Some("false")
    );

    let wrapped = client
        .get_page("/alice/site/src/branch/main/src/main.rs?wrap=1")
        .await;
    wrapped.assert_exists("#code.wrap");
    assert_eq!(
        wrapped.attr("#wrap-toggle", "href").unwrap(),
        "/alice/site/src/branch/main/src/main.rs"
    );
    assert_eq!(
        wrapped.attr("#wrap-toggle", "aria-pressed").as_deref(),
        Some("true")
    );

    // Tags work too, and the breadcrumbs name the path and the reference.
    let tag = client.get_page("/alice/site/src/tag/v1/src/main.rs").await;
    assert_eq!(tag.text("#ref-button strong"), "v1");
    assert_eq!(tag.count("#breadcrumb a"), 2);
    assert_eq!(
        tag.attr("#breadcrumb a:nth-of-type(2)", "href").unwrap(),
        "/alice/site/src/tag/v1/src"
    );
    assert_eq!(tag.text("#breadcrumb strong"), "main.rs");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn content_is_escaped_and_odd_paths_work() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page("/alice/site/src/branch/main/notes.txt").await;
    // The markup in the file is text, not markup.
    assert_eq!(page.count("#code b"), 0);
    assert!(page.text("tr#L2 code").contains("<b>three</b>"));
    let empty = client.get_page("/alice/site/src/branch/main/empty.txt").await;
    empty.assert_exists("#file-empty");
    let umlaut = client
        .get_page("/alice/site/src/branch/main/a%20b/%C3%BC.txt")
        .await;
    assert_eq!(umlaut.text("tr#L1 code"), "umlaut");
    assert_eq!(
        umlaut.attr("#raw-button", "href").unwrap(),
        "/alice/site/raw/branch/main/a%20b/%C3%BC.txt"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn previews_embed_the_raw_file_and_never_inline() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let raw = |p: &str| format!("/alice/site/raw/branch/main/{p}");
    let png = client.get("/alice/site/src/branch/main/pic.png").await;
    let page = png.page();
    assert_eq!(page.attr("#preview img", "src").unwrap(), raw("pic.png"));
    assert!(
        !png.header("content-security-policy")
            .unwrap()
            .contains("media-src")
    );

    // SVG is an image of the raw endpoint, its markup is not in the page.
    let svg = client.get("/alice/site/src/branch/main/logo.svg").await;
    let page = svg.page();
    assert_eq!(page.attr("#preview img", "src").unwrap(), raw("logo.svg"));
    assert_eq!(page.count("#preview svg"), 0);
    assert!(!svg.text().contains("alert(1)"));

    let pdf = client.get("/alice/site/src/branch/main/doc.pdf").await;
    assert_eq!(pdf.page().attr("#preview iframe", "src").unwrap(), raw("doc.pdf"));
    let csp = pdf.header("content-security-policy").unwrap();
    assert!(
        csp.contains("frame-src 'self'") && csp.contains("default-src 'none'"),
        "{csp}"
    );

    let audio = client.get("/alice/site/src/branch/main/song.mp3").await;
    assert_eq!(
        audio.page().attr("#preview audio", "src").unwrap(),
        raw("song.mp3")
    );
    assert!(
        audio
            .header("content-security-policy")
            .unwrap()
            .contains("media-src 'self'")
    );

    let video = client.get("/alice/site/src/branch/main/clip.mp4").await;
    assert_eq!(
        video.page().attr("#preview video", "src").unwrap(),
        raw("clip.mp4")
    );
    assert!(
        video
            .header("content-security-policy")
            .unwrap()
            .contains("media-src 'self'")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_fall_back_to_the_raw_file() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let huge = client.get_page("/alice/site/src/branch/main/huge.txt").await;
    huge.assert_exists("#too-large").assert_missing("#code");
    assert!(
        huge.text("#too-large").contains("600.0 KiB"),
        "{}",
        huge.text("#too-large")
    );
    assert_eq!(
        huge.attr("#raw-button", "href").unwrap(),
        "/alice/site/raw/branch/main/huge.txt"
    );
    let many = client.get_page("/alice/site/src/branch/main/many.txt").await;
    many.assert_exists("#too-large").assert_missing("#code");
    let binary = client.get_page("/alice/site/src/branch/main/data.bin").await;
    binary.assert_exists("#binary").assert_missing("#code");
    assert!(
        binary
            .attr("#download-button", "href")
            .unwrap()
            .ends_with("?download=1")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_submodules_and_lfs_pointers_have_their_own_views() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let link = client.get_page("/alice/site/src/tag/v1/src/link").await;
    assert_eq!(link.text("#symlink-target"), "../notes.txt");
    assert_eq!(
        link.attr("a#symlink-target", "href").unwrap(),
        "/alice/site/src/tag/v1/notes.txt"
    );
    link.assert_missing("#code");
    // A link that leaves the repository is shown, not followed.
    let out = client.get_page("/alice/site/src/tag/v1/src/out").await;
    assert_eq!(out.text("#symlink-target"), "../../outside");
    out.assert_missing("a#symlink-target");

    let sub = client.get_page("/alice/site/src/tag/v1/vendor/lib").await;
    assert!(
        sub.text("#submodule").contains(&w.first),
        "{}",
        sub.text("#submodule")
    );

    let lfs = client.get_page("/alice/site/src/tag/v1/model.bin").await;
    let text = lfs.text("#lfs");
    assert!(
        text.contains("12.1 KiB") && text.contains("4d7a214614ab"),
        "{text}"
    );
    lfs.assert_missing("#code");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_things_and_private_repositories_are_not_found() {
    let Some(w) = world().await else { return };
    let anonymous = w.server.client();
    for path in [
        "/alice/site/src/branch/main/nope.txt",
        "/alice/site/src/branch/nope/src/main.rs",
        "/alice/secret/src/branch/main/src/main.rs",
    ] {
        assert_eq!(anonymous.get(path).await.status(), 404, "{path}");
    }
    let bob = w.server.client();
    sign_in(&bob, "bob").await;
    assert_eq!(
        bob.get("/alice/secret/src/branch/main/src/main.rs")
            .await
            .status(),
        404
    );
    let alice = w.server.client();
    sign_in(&alice, "alice").await;
    assert_eq!(
        alice
            .get("/alice/secret/src/branch/main/src/main.rs")
            .await
            .status(),
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn german_texts() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let response = client
        .send(
            client
                .reqwest()
                .get(client.url("/alice/site/src/branch/main/src/main.rs"))
                .header("accept-language", "de"),
        )
        .await;
    let page = response.page();
    assert_eq!(page.text("#line-count"), "1 Zeile");
    assert_eq!(page.text("#raw-button"), "Rohdaten");
}

/// E07.19: the language bar on the repository home, and a 304 after the statistics changed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_home_page_shows_the_language_bar() {
    let Some(w) = world().await else { return };
    let ctx = w.server.services();
    let anonymous = w.server.client();
    let before = anonymous.get_page("/alice/site").await;
    let repo = cove_core::repos::get_repository(
        ctx,
        &cove_core::Actor::System,
        cove_core::repos::RepoRef::name("alice", "site"),
    )
    .await
    .unwrap();
    // The push queued the job, which may already have run. Without statistics after the page was loaded,
    // there were none while it was rendered either.
    if repo.languages.is_none() {
        assert_eq!(before.count("#language-bar"), 0);
    }
    cove_core::languages::compute(ctx, repo.id).await.unwrap();
    let after = anonymous.get_page("/alice/site").await;
    assert_eq!(after.count("#language-bar"), 1);
    assert!(
        after.text("#language-bar").contains("Rust"),
        "{}",
        after.text("#language-bar")
    );
    assert_eq!(after.count("#language-bar rect"), 1);
    // Not on the page of a directory.
    assert_eq!(
        anonymous
            .get_page("/alice/site/src/branch/main/src")
            .await
            .count("#language-bar"),
        0
    );
}
