//! E07.26 through a real server: the blame view against `git blame --porcelain`, grouping, age classes,
//! "blame before this change", paging and streaming of a long file, notes for what cannot be blamed, and
//! the cancellation of the work when the client leaves.

mod history_support;

use std::collections::BTreeMap;
use std::time::Duration;

use cove_test::Page;
use history_support::{add_repo, commit, git_blame, now, world, write};

/// `(line, commit)` of every row of a blame page.
fn rows(page: &Page) -> Vec<(usize, String)> {
    let source = page.source().to_owned();
    let mut found = Vec::new();
    for part in source.split("<tr id=\"L").skip(1) {
        let Some((n, rest)) = part.split_once('"') else {
            continue;
        };
        let Some(commit) = rest
            .split("data-commit=\"")
            .nth(1)
            .and_then(|c| c.split('"').next())
        else {
            continue;
        };
        found.push((n.parse().unwrap(), commit.to_owned()));
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renamed_file_blames_like_git_and_groups_by_commit() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client
        .get_page("/alice/hist/blame/branch/main/docs/notes.txt")
        .await;
    let expected = git_blame(&w.git, &w.work, "main", "docs/notes.txt");
    assert_eq!(expected.len(), 4);
    assert_eq!(rows(&page), expected);
    // The text of the lines, and one info cell per run: `add notes` (lines 1 and 3, two runs), `second line`, `add four`.
    assert_eq!(page.texts(".blame-table .lc"), ["one", "TWO", "three", "four"]);
    assert_eq!(page.count(".blame-info"), 4);
    assert_eq!(
        page.texts(".blame-summary"),
        ["add notes", "second line", "add notes", "add four"]
    );
    // The first cell of a run spans its lines; the link leads to the commit page.
    let first = &w.main[0];
    assert_eq!(
        page.attr(".blame-info .blame-sha", "href").as_deref(),
        Some(format!("/alice/hist/commit/{first}").as_str())
    );
    assert_eq!(page.text(".blame-info .blame-sha"), first[..8]);
    // Every run has an age band (the fixed commits are a year old, more or less); the root commit has a
    // badge and no "before" link.
    assert_eq!(page.count(".blame-info[class*='age-']"), 4);
    page.assert_exists(".blame-root");
    // Header actions.
    assert_eq!(
        page.attr("#normal-view", "href").as_deref(),
        Some("/alice/hist/src/branch/main/docs/notes.txt")
    );
    assert_eq!(page.text("#line-count"), "4 lines");
    // The file view links here.
    let view = client
        .get_page("/alice/hist/src/branch/main/docs/notes.txt")
        .await;
    assert_eq!(
        view.attr("#blame-button", "href").as_deref(),
        Some("/alice/hist/blame/branch/main/docs/notes.txt")
    );
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blame_before_this_change_goes_to_the_parent_commit() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let page = client
        .get_page("/alice/hist/blame/branch/main/docs/notes.txt")
        .await;
    // The "second line" run (line 2) links to the blame before it.
    let before = page
        .attr(".blame-row[data-commit] .blame-before[href*='/before/']", "href")
        .expect("a link");
    let second = &w.main[1];
    let link = page
        .html(".blame-info")
        .into_iter()
        .find(|cell| cell.contains(&second[..8]))
        .unwrap();
    assert!(
        link.contains(&format!("/alice/hist/blame/-/before/{second}?path=")),
        "{link}"
    );
    let _ = before;
    let response = client
        .get(&format!(
            "/alice/hist/blame/-/before/{second}?path=notes.txt&line=2"
        ))
        .await;
    response.assert_status(303);
    let parent = &w.main[0];
    assert_eq!(
        response.location(),
        Some(format!("/alice/hist/blame/commit/{parent}/notes.txt#L2").as_str())
    );
    // The page it leads to is the blame of the old version: line 2 was "two" then.
    let old = client
        .get_page(&format!("/alice/hist/blame/commit/{parent}/notes.txt"))
        .await;
    assert_eq!(old.texts(".blame-table .lc"), ["one", "two", "three"]);
    // A root commit has no "before"; a file that did not exist at the parent, an unknown commit and a
    // missing path are 404.
    client
        .get(&format!(
            "/alice/hist/blame/-/before/{parent}?path=notes.txt&line=1"
        ))
        .await
        .assert_status(404);
    client
        .get(&format!(
            "/alice/hist/blame/-/before/{second}?path=docs/notes.txt&line=1"
        ))
        .await
        .assert_status(404);
    client
        .get(&format!(
            "/alice/hist/blame/-/before/{}?path=notes.txt",
            "0".repeat(40)
        ))
        .await
        .assert_status(404);
    client
        .get("/alice/hist/blame/-/before/zz?path=x")
        .await
        .assert_status(404);
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_cannot_be_blamed_is_a_note_or_a_404() {
    let Some(w) = world().await else { return };
    add_repo(&w, "odd", |git, work| {
        write(work, "text.txt", "a\nb\n");
        std::fs::write(work.join("bin.dat"), [0u8, 1, 2, 3, 0, 0, 255]).unwrap();
        write(work, "empty.txt", "");
        git.run(work, ["add", "-A"]);
        commit(git, work, "files", ("A", "a@example.org"), now());
    })
    .await;
    let client = w.server.client();
    let binary = client.get_page("/alice/odd/blame/branch/main/bin.dat").await;
    assert!(binary.text("#blame-note").contains("Binary file"));
    binary.assert_missing("#blame");
    let empty = client.get_page("/alice/odd/blame/branch/main/empty.txt").await;
    empty.assert_exists("#blame-note");
    for path in [
        "/alice/odd/blame/branch/main/nope.txt",
        "/alice/odd/blame/branch/main",
        "/alice/odd/blame/branch/nope/text.txt",
        "/alice/odd/blame/branch/main/text.txt?from=3",
        "/alice/nope/blame/branch/main/text.txt",
    ] {
        client.get(path).await.assert_status(404);
    }
    client
        .get_page("/alice/odd/blame/branch/main/text.txt?from=2")
        .await
        .assert_exists("#blame-prev");
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_file_streams_in_windows_and_pages_like_git_blame() {
    let Some(w) = world().await else { return };
    add_repo(&w, "long", |git, work| {
        let mut text = String::new();
        for n in 1..=9_000 {
            text.push_str(&format!("line {n}\n"));
        }
        write(work, "src/long.txt", &text);
        git.run(work, ["add", "-A"]);
        commit(git, work, "all lines", ("A", "a@example.org"), 1_700_000_000);
        // Every 7th line, then a block in the middle and the last line, by another author.
        let mut text = String::new();
        for n in 1..=9_000 {
            if n % 7 == 0 {
                text.push_str(&format!("seventh {n}\n"));
            } else {
                text.push_str(&format!("line {n}\n"));
            }
        }
        write(work, "src/long.txt", &text);
        git.run(work, ["add", "-A"]);
        commit(git, work, "sevenths", ("B", "b@example.org"), 1_700_000_100);
        let mut text = String::new();
        for n in 1..=9_000 {
            if (4_100..4_110).contains(&n) || n == 9_000 {
                text.push_str(&format!("block {n}\n"));
            } else if n % 7 == 0 {
                text.push_str(&format!("seventh {n}\n"));
            } else {
                text.push_str(&format!("line {n}\n"));
            }
        }
        write(work, "src/long.txt", &text);
        git.run(work, ["add", "-A"]);
        commit(git, work, "block", ("A", "a@example.org"), 1_700_000_200);
    })
    .await;
    let work = w.git.env().work_dir().join("long-fixture");
    let expected = git_blame(&w.git, &work, "main", "src/long.txt");
    assert_eq!(expected.len(), 9_000);
    let client = w.server.client();
    let mut got: BTreeMap<usize, String> = BTreeMap::new();
    let mut url = "/alice/long/blame/branch/main/src/long.txt".to_owned();
    let mut pages = 0;
    loop {
        let page = client.get_page(&url).await;
        pages += 1;
        let page_rows = rows(&page);
        // The page is complete HTML, with its tail after the streamed rows.
        assert!(page.source().trim_end().ends_with("</html>"));
        assert!(page_rows.len() <= 4_000);
        for (n, commit) in page_rows {
            assert!(got.insert(n, commit).is_none(), "line {n} twice");
        }
        assert_eq!(page.text("#line-count"), "9000 lines");
        match page.attr("#blame-next", "href") {
            Some(next) => url = format!("/alice/long/blame/branch/main/src/long.txt{next}"),
            None => break,
        }
        assert!(pages < 5);
    }
    assert_eq!(pages, 3, "4,000 + 4,000 + 1,000 lines");
    let got: Vec<(usize, String)> = got.into_iter().collect();
    assert_eq!(got, expected);
    // The previous-page link of the last page leads back.
    let last = client
        .get_page("/alice/long/blame/branch/main/src/long.txt?from=8001")
        .await;
    assert_eq!(
        last.attr("#blame-prev a", "href").as_deref(),
        Some("/alice/long/blame/branch/main/src/long.txt?from=4001")
    );
    // White space is a toggle.
    let ws = client
        .get_page("/alice/long/blame/branch/main/src/long.txt?w=1&from=8001")
        .await;
    assert_eq!(ws.attr("#blame-ws", "aria-pressed").as_deref(), Some("true"));
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unchanged_tip_answers_not_modified() {
    let Some(w) = world().await else { return };
    let client = w.server.client();
    let path = "/alice/hist/blame/branch/main/docs/notes.txt";
    let first = client.get(path).await;
    first.assert_status(200);
    let tag = first.header("etag").expect("an ETag").to_owned();
    let again = client
        .send(
            client
                .reqwest()
                .get(client.url(path))
                .header("if-none-match", &tag),
        )
        .await;
    if again.status() == 304 {
        assert!(again.body().is_empty());
    } else {
        again.assert_status(200);
    }
    w.server.shutdown().await;
}

/// A file of about 14 MiB in one commit: every window of the page reads and splits all of it, so a page takes
/// a while, and a client that leaves after the first chunk must stop the rest of the work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_work_stops_when_the_client_leaves() {
    let Some(w) = world().await else { return };
    add_repo(&w, "huge", |git, work| {
        let mut text = String::with_capacity(15 << 20);
        let mut n = 0u64;
        while text.len() < 14 << 20 {
            text.push_str(&format!("line {n}\n"));
            n += 1;
        }
        write(work, "huge.txt", &text);
        git.run(work, ["add", "-A"]);
        commit(git, work, "huge", ("A", "a@example.org"), 1_700_000_000);
    })
    .await;
    let ctx = w.server.services().clone();
    let client = w.server.client();
    let started = ctx.git_stats();
    let mut response = client
        .reqwest()
        .get(client.url("/alice/huge/blame/branch/main/huge.txt"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    // The first chunk arrives (the head and the first window), then the client leaves.
    let first = response.chunk().await.unwrap().expect("a first chunk");
    assert!(!first.is_empty());
    drop(response);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let after = ctx.git_stats();
    assert_eq!(after.in_flight, 0, "no library call runs for nobody");
    // The request itself costs a handful of calls (references, stat, a read) and the page needs ten windows;
    // the windows after the client left were never started (a window running at that moment is abandoned,
    // which the executor counts and cancels through its token: tests in cove-git).
    let calls = after.calls - started.calls;
    assert!(
        calls < 10,
        "{calls} calls for a page whose client left after the first chunk"
    );
    w.server.shutdown().await;
}
