//! Tests of the code search. History is written through the library; no git program runs.

use std::time::Duration;

use super::*;
use crate::code::TestEdit;
use crate::{ExecutorOptions, GitExecutor, GitRepo, RepoStorage, repo_path};

const LONG: Duration = Duration::from_secs(60);
const T: i64 = 1_767_225_600;

struct Fixture {
    _dir: tempfile::TempDir,
    storage: RepoStorage,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let storage = RepoStorage::new(
        GitExecutor::new(ExecutorOptions::new().max_in_flight(4)),
        dir.path().join("repos"),
        dir.path().join("trash"),
    );
    let repo = GitRepo::init_bare(repo_path(storage.repos_dir(), 1)).unwrap();
    repo.test_set_head("main").unwrap();
    repo.test_commit(
        "main",
        &[
            TestEdit::file("a.txt", "alpha\nBeta needle\ngamma\ndelta\nNEEDLE again\nzeta\n"),
            TestEdit::file("src/lib.rs", "pub fn needle() {}\n// a needle\n"),
            TestEdit::file("src/deep/mod.rs", "fn needle_deep() {}\n"),
            TestEdit::file("docs/guide.md", "a needle in docs\n"),
            TestEdit::file("data.bin", "xx\0needle\0yy"),
            TestEdit::file("long.txt", format!("needle {}\n", "x".repeat(5000))),
            TestEdit::file("regex.txt", "id42 id7 idx\n"),
        ],
        "one",
        T,
    )
    .unwrap();
    Fixture { _dir: dir, storage }
}

fn request(pattern: &str) -> SearchCode {
    SearchCode {
        rev: "main".into(),
        pattern: pattern.into(),
        mode: SearchMode::Fixed,
        case_sensitive: false,
        whole_word: false,
        under: String::new(),
        include: Vec::new(),
        exclude: Vec::new(),
        before: 0,
        after: 0,
        after_position: None,
        max_matches: 100,
        max_files: 100,
        max_bytes: 1 << 20,
        max_line_bytes: 1000,
        budget: Duration::from_secs(30),
    }
}

async fn run(f: &Fixture, r: SearchCode) -> SearchResult {
    f.storage.search_code(1, r, LONG).await.unwrap()
}

fn paths(r: &SearchResult) -> Vec<&str> {
    r.files.iter().map(|f| f.path.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fixed_strings_and_regular_expressions() {
    let f = fixture();
    let r = run(&f, request("needle")).await;
    assert_eq!(
        paths(&r),
        [
            "a.txt",
            "docs/guide.md",
            "long.txt",
            "src/deep/mod.rs",
            "src/lib.rs"
        ]
    );
    assert_eq!(r.stopped, SearchStop::Complete);
    assert!(r.next.is_none());
    assert_eq!(r.binary_files, ["data.bin"]);
    assert_eq!(r.matches, 2 + 1 + 1 + 1 + 2);

    // Fixed text is not a pattern.
    assert!(run(&f, request("id\\d+")).await.files.is_empty());
    let mut rx = request(r"\bid\d+\b");
    rx.mode = SearchMode::Regex;
    let r = run(&f, rx).await;
    assert_eq!(paths(&r), ["regex.txt"]);
    assert_eq!(r.files[0].lines[0].column, Some(1));

    let mut bad = request("(");
    bad.mode = SearchMode::Regex;
    let err = f.storage.search_code(1, bad, LONG).await.unwrap_err();
    assert!(matches!(err, GitError::InvalidPattern(_)), "{err}");
    let err = f.storage.search_code(1, request(""), LONG).await.unwrap_err();
    assert!(matches!(err, GitError::InvalidPattern(_)), "{err}");
    let mut unknown = request("x");
    unknown.rev = "nope".into();
    assert!(matches!(
        f.storage.search_code(1, unknown, LONG).await.unwrap_err(),
        GitError::RevisionNotFound
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_and_whole_words() {
    let f = fixture();
    let mut r = request("NEEDLE");
    r.case_sensitive = true;
    let found = run(&f, r).await;
    assert_eq!(paths(&found), ["a.txt"]);
    assert_eq!(found.files[0].lines.len(), 1);
    assert_eq!(found.files[0].lines[0].number, 5);

    let mut w = request("needle");
    w.whole_word = true;
    let found = run(&f, w).await;
    // `needle_deep` and `needle()` are not whole words in the Rust sense of `_`, but `needle()` is.
    assert_eq!(
        paths(&found),
        ["a.txt", "docs/guide.md", "long.txt", "src/lib.rs"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn path_filters() {
    let f = fixture();
    let mut r = request("needle");
    r.include = vec!["*.rs".into()];
    assert_eq!(paths(&run(&f, r).await), ["src/deep/mod.rs", "src/lib.rs"]);

    let mut r = request("needle");
    r.under = "src".into();
    assert_eq!(paths(&run(&f, r).await), ["src/deep/mod.rs", "src/lib.rs"]);

    let mut r = request("needle");
    r.include = vec!["*.rs".into(), "*.md".into()];
    r.exclude = vec!["src/deep/**".into()];
    assert_eq!(paths(&run(&f, r).await), ["docs/guide.md", "src/lib.rs"]);

    let mut r = request("needle");
    r.exclude = vec!["*.txt".into(), "*.md".into()];
    assert_eq!(paths(&run(&f, r).await), ["src/deep/mod.rs", "src/lib.rs"]);

    let mut r = request("needle");
    r.under = "src".into();
    r.include = vec!["lib.rs".into()];
    assert_eq!(paths(&run(&f, r).await), ["src/lib.rs"]);

    let mut r = request("needle");
    r.under = "no/such".into();
    assert!(run(&f, r).await.files.is_empty());
    let mut r = request("needle");
    r.under = "../x".into();
    assert!(matches!(
        f.storage.search_code(1, r, LONG).await.unwrap_err(),
        GitError::InvalidPath
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_lines() {
    let f = fixture();
    let mut r = request("gamma");
    r.before = 1;
    r.after = 2;
    let found = run(&f, r).await;
    let lines: Vec<(u64, bool)> = found.files[0]
        .lines
        .iter()
        .map(|l| (l.number, l.is_match))
        .collect();
    assert_eq!(lines, [(2, false), (3, true), (4, false), (5, false)]);
    assert_eq!(found.matches, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_lines_are_cut() {
    let f = fixture();
    let mut r = request("needle");
    r.include = vec!["long.txt".into()];
    r.max_line_bytes = 100;
    let found = run(&f, r).await;
    let line = &found.files[0].lines[0];
    assert!(line.truncated);
    assert_eq!(line.text.len(), 100);
}

/// Pages of `max_matches` matches, followed by cursor, give the same lines as one big search.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resuming_continues_after_the_last_line() {
    let f = fixture();
    let mut all = request("needle");
    all.after = 1;
    let whole = run(&f, all.clone()).await;
    let expected: Vec<(String, u64)> = whole
        .files
        .iter()
        .flat_map(|file| {
            file.lines
                .iter()
                .filter(|l| l.is_match)
                .map(|l| (file.path.clone(), l.number))
        })
        .collect();
    assert_eq!(expected.len(), 7);

    for step in [1usize, 2, 3] {
        let mut seen = Vec::new();
        let mut position = None;
        let mut pages = 0;
        loop {
            let mut r = all.clone();
            r.max_matches = step;
            r.after_position = position.clone();
            let page = run(&f, r).await;
            pages += 1;
            assert!(pages < 20);
            for file in &page.files {
                for line in file.lines.iter().filter(|l| l.is_match) {
                    seen.push((file.path.clone(), line.number));
                }
            }
            match page.next {
                Some(p) => {
                    assert!(page.matches <= step);
                    assert_ne!(page.stopped, SearchStop::Complete);
                    position = Some(p);
                }
                None => {
                    assert_eq!(page.stopped, SearchStop::Complete);
                    break;
                }
            }
        }
        assert_eq!(seen, expected, "step {step}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn caps_on_files_and_bytes_say_why_the_search_stopped() {
    let f = fixture();
    let mut r = request("needle");
    r.max_files = 2;
    let page = run(&f, r.clone()).await;
    assert_eq!(page.stopped, SearchStop::Files);
    assert_eq!(paths(&page), ["a.txt", "docs/guide.md"]);
    let next = page.next.unwrap();
    assert_eq!(next.line, SearchPosition::FILE_DONE);
    r.after_position = Some(next);
    r.max_files = 100;
    let rest = run(&f, r).await;
    assert_eq!(paths(&rest), ["long.txt", "src/deep/mod.rs", "src/lib.rs"]);
    assert_eq!(rest.stopped, SearchStop::Complete);

    // Bytes: the first line is always returned, later ones stop the search.
    let mut b = request("needle");
    b.max_bytes = 10;
    let page = run(&f, b).await;
    assert_eq!(page.stopped, SearchStop::Bytes);
    assert_eq!(page.matches, 1);
    assert!(page.next.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_exhausted_time_budget_stops_the_search() {
    let f = fixture();
    let mut r = request("needle");
    r.budget = Duration::ZERO;
    let page = run(&f, r).await;
    assert_eq!(page.stopped, SearchStop::Time);
    assert!(page.files.is_empty());
    assert!(page.next.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_call_ends_with_the_deadline() {
    let f = fixture();
    let err = f
        .storage
        .search_code(1, request("needle"), Duration::ZERO)
        .await
        .unwrap_err();
    assert!(matches!(err, GitError::DeadlineExceeded), "{err}");
}
