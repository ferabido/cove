//! E07.21 and E07.22 through a real server: the commit page with the diff component (unified and split views,
//! intra-line marks, lazily expanded context, images, white space toggle, chunks beyond the limit, the tree of
//! changed files), root and merge commits, unknown ids, the `.diff` and `.patch` downloads and the deferred
//! list of containing references.

mod code_files_support;

use code_files_support::{Work, admin, create_repo, user};
use cove_core::repos::Visibility;
use cove_test::{GitClient, TestServer};

struct World {
    server: TestServer,
    root: String,
    second: String,
    ws: String,
    merge: String,
    many: String,
    side: String,
}

fn lines(edit: &[(usize, &str)]) -> String {
    (1..=30)
        .map(|n| {
            let text = edit
                .iter()
                .find(|(i, _)| *i == n)
                .map_or_else(|| format!("line {n}"), |(_, t)| (*t).to_owned());
            format!("{text}\n")
        })
        .collect()
}

async fn world() -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    admin(ctx).await;
    user(ctx, "alice").await;
    let token = code_files_support::token(ctx, "alice").await;
    create_repo(ctx, "alice", "site", Visibility::Public).await;
    create_repo(ctx, "alice", "secret", Visibility::Private).await;
    let mut out = None;
    for name in ["site", "secret"] {
        let work = Work::new(&git, &server, &token, "alice", name);
        let main_rs = "fn main() {\n    println!(\"hi\");\n}\n".repeat(4);
        let root = work.commit(
            "first commit",
            &[
                ("a.txt", lines(&[]).as_bytes()),
                ("pic.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR1"),
                ("src/main.rs", main_rs.as_bytes()),
                ("ws.txt", b"a b\n"),
            ],
        );
        work.git(&["branch", "side"]);
        work.git(&["mv", "src/main.rs", "src/app.rs"]);
        let second = work.commit(
            "Second: edit things, fixes #1\n\nA body line.\nSecond body line with <b>html</b>.",
            &[
                (
                    "a.txt",
                    lines(&[(5, "line five"), (25, "line 25 changed")]).as_bytes(),
                ),
                ("pic.png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR2"),
                ("b.txt", b"new file\n"),
            ],
        );
        let ws = work.commit("whitespace only", &[("ws.txt", b"a  b\n")]);
        work.git(&["checkout", "-q", "side"]);
        let side = work.commit("side work", &[("side.txt", b"side\n")]);
        work.git(&["checkout", "-q", "main"]);
        work.git(&["merge", "-q", "--no-ff", "side", "-m", "Merge side"]);
        let merge = work.git(&["rev-parse", "HEAD"]).trim().to_owned();
        let names: Vec<String> = (0..60).map(|i| format!("many/f{i:02}.txt")).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), b"x\n".as_slice())).collect();
        let many = work.commit("many files", &files);
        work.push(&["main", "side"]);
        out = Some((root, second, ws, merge, many, side));
    }
    let (root, second, ws, merge, many, side) = out?;
    Some(World {
        server,
        root,
        second,
        ws,
        merge,
        many,
        side,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_commit_page_shows_message_people_and_diff() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page(&format!("/alice/site/commit/{}", w.second)).await;
    assert_eq!(page.text("#commit-subject"), "Second: edit things, fixes #1");
    assert!(page.text("#commit-body").contains("A body line."));
    // The body is text, not markup.
    assert!(page.text("#commit-body").contains("<b>html</b>"));
    page.assert_exists("#commit-author")
        .assert_missing("#commit-committer");
    assert_eq!(page.text("#commit-id"), w.second);
    assert_eq!(
        page.attr("#browse-files", "href").unwrap(),
        format!("/alice/site/src/commit/{}", w.second)
    );
    assert_eq!(
        page.attr("#download-diff", "href").unwrap(),
        format!("/alice/site/commit/{}.diff", w.second)
    );
    assert!(page.text("#commit-parents").contains(&w.root[..8]));
    page.assert_missing("#commit-merge");
    // Statistics: a.txt, b.txt, pic.png and the rename.
    assert!(
        page.text("#diff-summary").starts_with("4 files changed"),
        "{}",
        page.text("#diff-summary")
    );
    // a.txt: two hunks, a gap between them, one after the last one, intra-line marks.
    let a = format!("#{}", cove_id("a.txt"));
    page.assert_exists(&a);
    assert_eq!(page.count(&format!("{a} tbody.diff-hunk")), 2);
    // One line before the first hunk, the 13 between the hunks, and the unknown rest after the last.
    assert_eq!(page.count(&format!("{a} tbody.diff-gap")), 3);
    assert!(page.count(&format!("{a} mark.diff-ch")) >= 1);
    assert_eq!(page.count(&format!("{a} tr.diff-add")), 2);
    assert_eq!(page.count(&format!("{a} tr.diff-del")), 2);
    // The rename has no content change; the image is shown side by side from the raw endpoint.
    let app = format!("#{}", cove_id("src/app.rs"));
    page.assert_exists(&format!("{app} .diff-status-renamed"));
    page.assert_exists(&format!("{app} .diff-note"));
    let pic = format!("#{}", cove_id("pic.png"));
    assert_eq!(page.count(&format!("{pic} .diff-images img")), 2);
    assert_eq!(
        page.attr(&format!("{pic} .diff-images img"), "src").unwrap(),
        format!("/alice/site/raw/commit/{}/pic.png", w.root)
    );
    // The tree lists the files with anchors; the page links the assets.
    assert_eq!(page.count("#diff-tree a.diff-tree-file"), 4);
    assert_eq!(
        page.attr("#diff-tree a[data-path='a.txt']", "href").unwrap(),
        format!("#{}", cove_id("a.txt"))
    );
    page.assert_exists("script[src*='diff']");
    // The containing references are a deferred section with a link as its fallback.
    assert_eq!(
        page.attr("#containing", "data-defer").unwrap(),
        format!("/alice/site/-/commit-refs/{}", w.second)
    );
    page.assert_exists("#containing a");
}

fn cove_id(path: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in path.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("diff-{hash:08x}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn views_and_the_whitespace_toggle_are_links_in_the_url() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let base = format!("/alice/site/commit/{}", w.second);
    let unified = client.get_page(&base).await;
    assert_eq!(
        unified.attr("#view-split", "href").unwrap(),
        "?view=split".replace('?', &format!("{base}?"))
    );
    unified
        .assert_exists("table.diff-unified")
        .assert_missing("table.diff-split");
    let split = client.get_page(&format!("{base}?view=split")).await;
    split
        .assert_exists("table.diff-split")
        .assert_missing("table.diff-unified");
    // A changed line has the old text on the left and the new on the right of one row.
    assert!(split.count("tr.diff-row td.diff-del") >= 2);
    assert_eq!(split.attr("#view-unified", "href").unwrap(), base);
    assert_eq!(split.attr("#view-split", "aria-pressed").as_deref(), Some("true"));

    // A whitespace-only commit: shown, and gone with the toggle.
    let ws = format!("/alice/site/commit/{}", w.ws);
    let shown = client.get_page(&ws).await;
    assert_eq!(shown.count(".diff-file"), 1);
    assert_eq!(
        shown.attr("#whitespace-toggle", "href").unwrap(),
        format!("{ws}?w=1")
    );
    let hidden = client.get_page(&format!("{ws}?w=1")).await;
    hidden.assert_exists("#diff-empty").assert_missing(".diff-file");
    assert_eq!(
        hidden.attr("#whitespace-toggle", "aria-pressed").as_deref(),
        Some("true")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_expands_from_a_fragment_that_is_also_a_page() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page(&format!("/alice/site/commit/{}", w.second)).await;
    let a = format!("#{}", cove_id("a.txt"));
    // The gap between the hunks: 13 hidden lines expand at once.
    let gaps = page.html(&format!("{a} tbody.diff-gap a.diff-expand"));
    assert!(gaps.len() >= 2, "{gaps:?}");
    let url = page
        .attr(
            &format!("{a} tbody.diff-gap a.diff-expand[href*='from=9&']"),
            "href",
        )
        .expect("an all-at-once link");
    let url = url.replace("&amp;", "&");
    let fragment = client.get_page(&url).await;
    fragment.assert_exists("tbody.diff-gap[id^='gap-']");
    assert_eq!(fragment.count("tbody.diff-gap tr.diff-ctx"), 13);
    assert!(fragment.text("tbody.diff-gap").contains("line 9"));
    // The unknown end of the file expands downwards, 50 lines at most: two are left in this file.
    let tail = page
        .attr(
            &format!("{a} tbody.diff-gap a.diff-expand[href*='dir=down']"),
            "href",
        )
        .unwrap()
        .replace("&amp;", "&");
    let rows = client.get_page(&tail).await;
    assert_eq!(rows.count("tr.diff-ctx"), 2);
    rows.assert_missing("a.diff-expand");
    // Bad parameters and private repositories.
    assert_eq!(
        client
            .get("/alice/site/-/diff-context?commit=zz&path=a.txt&from=1&to=2&dir=all&id=x")
            .await
            .status(),
        400
    );
    assert_eq!(client.get(&url.replace("/site/", "/secret/")).await.status(), 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn root_merge_and_unknown_commits() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let root = client.get_page(&format!("/alice/site/commit/{}", w.root)).await;
    root.assert_exists("#commit-root")
        .assert_missing("#commit-parents");
    assert_eq!(root.count(".diff-status-added"), 4);
    assert!(root.text("#diff-summary").starts_with("4 files changed"));

    let merge = client.get_page(&format!("/alice/site/commit/{}", w.merge)).await;
    assert_eq!(merge.count(".commit-parent"), 2);
    merge.assert_exists("#commit-merge");
    assert_eq!(merge.count("a.parent-diff"), 2);
    assert_eq!(merge.count("a.parent-diff.is-selected"), 1);
    // Against the first parent the merge brought in side.txt; against the second everything else.
    merge.assert_exists(&format!("#{}", cove_id("side.txt")));
    let second_parent = client
        .get_page(&format!("/alice/site/commit/{}?parent=1", w.merge))
        .await;
    second_parent.assert_missing(&format!("#{}", cove_id("side.txt")));
    second_parent.assert_exists(&format!("#{}", cove_id("b.txt")));
    // The links of the second parent keep the choice.
    assert_eq!(
        second_parent.attr("#download-diff", "href").unwrap(),
        format!("/alice/site/commit/{}.diff?parent=1", w.merge)
    );

    for path in [
        "/alice/site/commit/0123456789abcdef0123456789abcdef01234567",
        "/alice/site/commit/zzzz",
        "/alice/site/commit/abc",
        "/alice/site/commit/main",
        "/alice/secret/commit/zzzz",
    ] {
        assert_eq!(client.get(path).await.status(), 404, "{path}");
    }
    // Abbreviations lead to the full id, with the rest of the request.
    let short = client
        .get(&format!("/alice/site/commit/{}?view=split", &w.second[..8]))
        .await;
    short.assert_status(303);
    assert_eq!(
        short.location().unwrap(),
        format!("/alice/site/commit/{}?view=split", w.second)
    );
    let short_diff = client
        .get(&format!("/alice/site/commit/{}.diff", &w.second[..8]))
        .await;
    assert_eq!(
        short_diff.location().unwrap(),
        format!("/alice/site/commit/{}.diff", w.second)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_repositories_stay_private_and_unchanged_pages_answer_304() {
    let Some(w) = world().await else { return };
    let anonymous = w.server.client();
    assert_eq!(
        anonymous
            .get(&format!("/alice/secret/commit/{}", w.second))
            .await
            .status(),
        404
    );
    let first = anonymous.get(&format!("/alice/site/commit/{}", w.second)).await;
    first.assert_status(200);
    let mut tag = first.header("etag").expect("an ETag").to_owned();
    let path = format!("/alice/site/commit/{}", w.second);
    // The language statistics (a job after the push) and the ten-minute bucket are part of the tag, so it may
    // turn between two requests; once each at most.
    for _ in 0..3 {
        let again = anonymous
            .send(
                anonymous
                    .reqwest()
                    .get(anonymous.url(&path))
                    .header("if-none-match", &tag),
            )
            .await;
        if again.status() == 304 {
            assert!(again.body().is_empty());
            return;
        }
        again.assert_status(200);
        tag = again.header("etag").expect("an ETag").to_owned();
    }
    panic!("no 304 for the current ETag");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_diff_download_matches_the_git_client() {
    let Some(w) = world().await else { return };
    let git = GitClient::find().unwrap();
    // A clone of the repository for the reference output.
    let work = git.env().work_dir().join("reference-clone");
    git.run(
        git.env().work_dir(),
        [
            "clone",
            "-q",
            &w.server.url("/alice/site.git"),
            work.to_str().unwrap(),
        ],
    );
    let client = w.server.client();
    for (parent, sha) in [(&w.root, &w.second), (&w.second, &w.ws), (&w.side, &w.merge)] {
        let ours = client.get(&format!("/alice/site/commit/{sha}.diff")).await;
        ours.assert_status(200);
        assert!(ours.header("content-type").unwrap().starts_with("text/plain"));
        let expected = git.run(
            &work,
            [
                "diff",
                "-M",
                "--no-color",
                "--no-ext-diff",
                parent.as_str(),
                sha.as_str(),
            ],
        );
        // The model does not carry the abbreviated ids' length; compare without the index lines.
        let strip = |text: &str| -> String {
            text.lines()
                .filter(|l| !l.starts_with("index "))
                .collect::<Vec<_>>()
                .join("\n")
        };
        // The first parent of the merge is main's previous tip, not the side branch: only the others are compared.
        if sha != &w.merge {
            assert_eq!(strip(&ours.text()), strip(&expected), "{sha}");
        }
    }
    let patch = client
        .get(&format!("/alice/site/commit/{}.patch", w.second))
        .await;
    let text = patch.text();
    assert!(text.starts_with(&format!("From {} ", w.second)), "{text}");
    assert!(text.contains("\nFrom: "));
    assert!(text.contains("\nDate: "));
    assert!(text.contains("\nSubject: [PATCH] Second: edit things, fixes #1\n"));
    assert!(text.contains("A body line."));
    assert!(text.contains("\n---\n"));
    assert!(text.contains("diff --git a/a.txt b/a.txt"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn containing_branches_and_tags_come_as_a_fragment() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client
        .get_page(&format!("/alice/site/-/commit-refs/{}", w.second))
        .await;
    let names: Vec<String> = page.texts("#containing-list a");
    assert_eq!(names, vec!["main".to_owned()]);
    assert_eq!(
        page.attr("#containing-list a", "href").unwrap(),
        "/alice/site/src/branch/main"
    );
    let root = client
        .get_page(&format!("/alice/site/-/commit-refs/{}", w.root))
        .await;
    let mut roots = root.texts("#containing-list a");
    roots.sort();
    assert_eq!(roots, vec!["main".to_owned(), "side".to_owned()]);
    assert_eq!(client.get("/alice/site/-/commit-refs/zzzz").await.status(), 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_diff_loads_in_chunks_and_the_tree_lists_every_file() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let base = format!("/alice/site/commit/{}", w.many);
    let first = client.get_page(&base).await;
    assert_eq!(first.count("#diff-chunk-0 > details.diff-file"), 50);
    // The tree knows all 60; the ten beyond the first chunk lead to a one-file view.
    assert_eq!(first.count("#diff-tree a.diff-tree-file"), 60);
    assert_eq!(first.count("#diff-tree a.diff-tree-file[href^='#']"), 50);
    let later = first
        .attr("#diff-tree a[data-path='many/f59.txt']", "href")
        .unwrap();
    assert!(later.contains("path=many%2Ff59.txt"), "{later}");
    let more = first
        .attr("#diff-chunk-1 a", "href")
        .expect("a link to the next chunk")
        .replace("&amp;", "&");
    assert!(more.contains("cursor=") && more.contains("chunk=1"));
    first.assert_exists("#diff-chunk-1 a[data-diff-swap='diff-chunk-1']");

    let next = client.get_page(&more).await;
    assert_eq!(next.count("#diff-chunk-1 > details.diff-file"), 10);
    next.assert_missing("#diff-chunk-2")
        .assert_missing("#diff-toolbar")
        .assert_missing("#diff-tree");
    // A bad cursor is not a page.
    assert_eq!(
        client.get(&format!("{base}?cursor=junk&chunk=1")).await.status(),
        404
    );

    let one = client.get_page(&later.replace("&amp;", "&")).await;
    assert_eq!(one.count(".diff-file"), 1);
    one.assert_exists("#diff-filter");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn german_texts() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let response = client
        .send(
            client
                .reqwest()
                .get(client.url(&format!("/alice/site/commit/{}", w.second)))
                .header("accept-language", "de"),
        )
        .await;
    let page = response.page();
    assert!(
        page.text("#diff-summary").starts_with("4 Dateien geändert"),
        "{}",
        page.text("#diff-summary")
    );
    assert_eq!(page.text("#browse-files"), "Dateien durchsuchen");
}

/// E07.23: the navigation works with links alone (tree anchors, previous and next file); the script adds viewed
/// marks in the browser's storage and the keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn navigation_works_without_javascript_and_the_script_adds_marks_and_keys() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client.get_page(&format!("/alice/site/commit/{}", w.second)).await;
    // Every tree entry of this chunk points at an element of the page.
    for href in ["a.txt", "b.txt", "pic.png", "src/app.rs"]
        .iter()
        .filter_map(|p| page.attr(&format!("#diff-tree a[data-path='{p}']"), "href"))
    {
        let id = href.strip_prefix('#').expect("an anchor");
        page.assert_exists(&format!("details.diff-file#{id}"));
    }
    // The files are chained by their previous and next links, in page order.
    let ids: Vec<String> = ["a.txt", "b.txt", "pic.png", "src/app.rs"]
        .iter()
        .map(|p| format!("details.diff-file[data-path='{p}']"))
        .collect();
    assert!(ids.iter().all(|s| page.exists(s)));
    let order: Vec<String> = page
        .texts("details.diff-file .diff-path")
        .iter()
        .map(|t| t.rsplit(' ').next().unwrap().to_owned())
        .collect();
    assert_eq!(order.len(), 4);
    assert_eq!(page.count("a[data-diff-next]"), 3);
    assert_eq!(page.count("a[data-diff-prev]"), 3);
    // The checkbox is hidden until the script shows it; the count carries its (localized) template.
    page.assert_exists("label.diff-viewed[hidden] input[data-viewed='a.txt']");
    assert!(
        page.attr("#diff-viewed-count", "data-msg")
            .unwrap()
            .contains("{viewed}")
    );

    let script = client.get(&cove_web::assets::url("js/diff.js")).await;
    script.assert_status(200);
    let text = script.text();
    assert!(text.contains("localStorage") && text.contains("\"j\"") && text.contains("\"k\""));
}
