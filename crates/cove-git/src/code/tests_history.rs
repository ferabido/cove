//! Unit tests of history, counts, commit details and blame (E07.3). History is written through the
//! library; no git program runs.

use std::time::Duration;

use super::*;
use crate::{ExecutorOptions, GitExecutor, GitRepo, ObjectId, RepoStorage, repo_path};

const LONG: Duration = Duration::from_secs(60);
const T: i64 = 1_767_225_600;

struct Fixture {
    _dir: tempfile::TempDir,
    storage: RepoStorage,
    repo: GitRepo,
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
    Fixture {
        _dir: dir,
        storage,
        repo,
    }
}

fn query(rev: &str, limit: usize) -> LogQuery {
    LogQuery {
        rev: rev.to_owned(),
        limit,
        ..LogQuery::default()
    }
}

/// Reads every page of `base` with `page` commits each; returns the ids in order.
async fn paged(f: &Fixture, base: &LogQuery, page: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut q = LogQuery {
        limit: page,
        ..base.clone()
    };
    loop {
        let got = f.storage.log(1, q.clone(), LONG).await.unwrap();
        assert!(got.items.len() <= page);
        out.extend(got.items.iter().map(|c| c.id.to_hex()));
        match got.next {
            Some(next) => {
                assert!(!got.items.is_empty());
                q.resume = Some(next);
            }
            None => return out,
        }
        assert!(out.len() < 10_000, "the log does not end");
    }
}

async fn whole(f: &Fixture, base: &LogQuery) -> Vec<String> {
    paged(f, base, 10_000).await
}

/// A linear history of `n` commits on main, each touching `f<i % 3>.txt`; commit `i` has time `T + i`.
fn linear(f: &Fixture, n: usize) -> Vec<ObjectId> {
    (0..n)
        .map(|i| {
            f.repo
                .test_commit(
                    "main",
                    &[TestEdit::file(&format!("f{}.txt", i % 3), format!("v{i}\n"))],
                    &format!("commit {i}\n\nbody {i}"),
                    T + i as i64,
                )
                .unwrap()
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn linear_pages_join_up_for_every_page_size() {
    let f = fixture();
    let ids = linear(&f, 25);
    let want: Vec<String> = ids.iter().rev().map(ObjectId::to_hex).collect();
    for size in [1, 2, 7, 24, 25, 26] {
        assert_eq!(
            paged(&f, &query("HEAD", size), size).await,
            want,
            "page size {size}"
        );
    }
    let first = f.storage.log(1, query("main", 3), LONG).await.unwrap();
    assert_eq!(first.start, Some(ids[24]));
    assert_eq!(first.items[0].summary(), "commit 24");
    assert_eq!(first.items[0].message, "commit 24\n\nbody 24");
    assert!(first.items[0].parents.contains(&ids[23]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn merges_and_equal_dates_page_without_loss_or_repeats() {
    let f = fixture();
    let base = f
        .repo
        .test_commit("main", &[TestEdit::file("a", "0")], "base", T)
        .unwrap();
    f.repo.set_reference("refs/heads/side", base).unwrap();
    // Two lines of history with interleaved and equal dates, merged twice.
    let mut last_side = base;
    for i in 1..=6 {
        f.repo
            .test_commit(
                "main",
                &[TestEdit::file("m", format!("{i}"))],
                &format!("main {i}"),
                T + i * 2,
            )
            .unwrap();
        last_side = f
            .repo
            .test_commit(
                "side",
                &[TestEdit::file("s", format!("{i}"))],
                &format!("side {i}"),
                T + i * 2,
            )
            .unwrap();
        if i == 3 {
            f.repo
                .test_commit_with("main", &[last_side], &[], "merge one", T + i * 2 + 1)
                .unwrap();
        }
    }
    f.repo
        .test_commit_with("main", &[last_side], &[], "merge two", T + 100)
        .unwrap();
    // A short branch off the middle, merged late, with the same date as another commit.
    let all = whole(&f, &query("main", 10_000)).await;
    assert_eq!(all.len(), 1 + 6 + 6 + 2);
    let unique: std::collections::HashSet<_> = all.iter().collect();
    assert_eq!(unique.len(), all.len());
    for size in [1, 2, 3, 5, 8] {
        assert_eq!(
            paged(&f, &query("main", size), size).await,
            all,
            "page size {size}"
        );
    }
    let first_parent = LogQuery {
        first_parent: true,
        ..query("main", 100)
    };
    let fp = whole(&f, &first_parent).await;
    assert_eq!(fp.len(), 1 + 6 + 2);
    assert_eq!(paged(&f, &first_parent, 2).await, fp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_commits_with_one_date_page_without_repeats() {
    let f = fixture();
    let base = f
        .repo
        .test_commit("main", &[TestEdit::file("a", "0")], "base", T)
        .unwrap();
    f.repo.set_reference("refs/heads/side", base).unwrap();
    for i in 0..8 {
        f.repo
            .test_commit("main", &[TestEdit::file("m", format!("{i}"))], "m", T)
            .unwrap();
        f.repo
            .test_commit("side", &[TestEdit::file("s", format!("{i}"))], "s", T)
            .unwrap();
    }
    let side = f.storage.resolve_revision(1, "side", LONG).await.unwrap().commit;
    f.repo.test_commit_with("main", &[side], &[], "merge", T).unwrap();
    let all = whole(&f, &query("main", 10_000)).await;
    assert_eq!(all.len(), 18);
    for size in [1, 2, 3, 4, 7] {
        let got = paged(&f, &query("main", size), size).await;
        let mut a = got.clone();
        a.sort();
        let mut b = all.clone();
        b.sort();
        assert_eq!(a, b, "page size {size}: same commits, none twice");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn path_author_and_message_filters_page_like_the_whole_log() {
    let f = fixture();
    let ids = linear(&f, 30);
    // f0.txt changes in commits 0, 3, 6, ...
    let q = LogQuery {
        path: Some("f0.txt".into()),
        ..query("main", 100)
    };
    let all = whole(&f, &q).await;
    let want: Vec<String> = (0..30)
        .filter(|i| i % 3 == 0)
        .rev()
        .map(|i| ids[i].to_hex())
        .collect();
    assert_eq!(all, want);
    for size in [1, 2, 3, 4] {
        assert_eq!(paged(&f, &q, size).await, want, "page size {size}");
    }
    // A directory-less pathspec is literal: no globbing.
    let glob = LogQuery {
        path: Some("*.txt".into()),
        ..query("main", 100)
    };
    assert!(whole(&f, &glob).await.is_empty());

    let by_message = LogQuery {
        message: Some("BODY 1".into()),
        ..query("main", 100)
    };
    let found = whole(&f, &by_message).await;
    // body 1, 10..19
    assert_eq!(found.len(), 11);
    assert_eq!(paged(&f, &by_message, 3).await, found);
    let by_author = LogQuery {
        author: Some("cove test".into()),
        ..query("main", 100)
    };
    assert_eq!(whole(&f, &by_author).await.len(), 30);
    let nobody = LogQuery {
        author: Some("nobody".into()),
        ..query("main", 100)
    };
    assert!(whole(&f, &nobody).await.is_empty());
    let both = LogQuery {
        path: Some("f1.txt".into()),
        message: Some("body 2".into()),
        ..query("main", 100)
    };
    // f1.txt: 1,4,7,10,13,16,19,22,25,28; "body 2": 2, 20..29 => 22, 25, 28
    let got = whole(&f, &both).await;
    assert_eq!(got.len(), 3);
    assert_eq!(paged(&f, &both, 1).await, got);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn excluded_revisions_make_a_range() {
    let f = fixture();
    let ids = linear(&f, 10);
    f.repo.set_reference("refs/tags/v1", ids[4]).unwrap();
    let range = LogQuery {
        exclude: vec!["v1".into()],
        ..query("main", 100)
    };
    let all = whole(&f, &range).await;
    assert_eq!(all.len(), 5);
    assert_eq!(paged(&f, &range, 2).await, all);
    let none = LogQuery {
        exclude: vec!["main".into()],
        ..query("v1", 100)
    };
    assert!(whole(&f, &none).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_input_and_cursors_are_refused() {
    let f = fixture();
    linear(&f, 3);
    let s = &f.storage;
    assert!(matches!(
        s.log(1, query("nope", 5), LONG).await,
        Err(GitError::RevisionNotFound)
    ));
    let bad_path = LogQuery {
        path: Some("../x".into()),
        ..query("main", 5)
    };
    assert!(matches!(
        s.log(1, bad_path, LONG).await,
        Err(GitError::InvalidPath)
    ));
    let bad_cursor = LogQuery {
        resume: Some(LogResume {
            frontier: vec!["0123456789abcdef0123456789abcdef01234567".into()],
            ..LogResume::default()
        }),
        ..query("main", 5)
    };
    assert!(matches!(
        s.log(1, bad_cursor, LONG).await,
        Err(GitError::InvalidCursor)
    ));
    let garbage = LogQuery {
        resume: Some(LogResume {
            frontier: vec!["zz".into()],
            ..LogResume::default()
        }),
        ..query("main", 5)
    };
    assert!(matches!(
        s.log(1, garbage, LONG).await,
        Err(GitError::InvalidCursor)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renames_are_followed_on_request() {
    let f = fixture();
    let body: String = (0..30).map(|i| format!("line number {i}\n")).collect();
    let c1 = f
        .repo
        .test_commit("main", &[TestEdit::file("old.txt", &body)], "add old", T)
        .unwrap();
    let c2 = f
        .repo
        .test_commit(
            "main",
            &[TestEdit::file("old.txt", format!("{body}more\n"))],
            "edit old",
            T + 10,
        )
        .unwrap();
    let c3 = f
        .repo
        .test_commit(
            "main",
            &[
                TestEdit::Remove("old.txt".into()),
                TestEdit::file("dir/new.txt", format!("{body}more\n")),
            ],
            "rename",
            T + 20,
        )
        .unwrap();
    let c4 = f
        .repo
        .test_commit(
            "main",
            &[TestEdit::file("dir/new.txt", format!("{body}more\nand more\n"))],
            "edit new",
            T + 30,
        )
        .unwrap();
    let plain = LogQuery {
        path: Some("dir/new.txt".into()),
        ..query("main", 100)
    };
    assert_eq!(
        whole(&f, &plain).await,
        [c4.to_hex(), c3.to_hex()],
        "without follow the history stops at the rename"
    );
    let follow = LogQuery {
        follow: true,
        ..plain.clone()
    };
    let want = [c4, c3, c2, c1].map(|c| c.to_hex());
    assert_eq!(whole(&f, &follow).await, want);
    let got = f
        .storage
        .log(
            1,
            LogQuery {
                limit: 100,
                ..follow.clone()
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(got.path.as_deref(), Some("old.txt"));
    assert_eq!(paged(&f, &follow, 1).await, want);
    assert_eq!(paged(&f, &follow, 3).await, want);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counts_commits_of_a_revision_a_range_and_a_path() {
    let f = fixture();
    let ids = linear(&f, 12);
    f.repo.set_reference("refs/tags/v1", ids[3]).unwrap();
    let s = &f.storage;
    let all = s
        .count_commits(
            1,
            CountCommits {
                rev: "main".into(),
                ..CountCommits::default()
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!((all.count, all.commit), (12, ids[11]));
    let range = s
        .count_commits(
            1,
            CountCommits {
                rev: "main".into(),
                exclude: vec!["v1".into()],
                path: None,
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(range.count, 8);
    let path = s
        .count_commits(
            1,
            CountCommits {
                rev: "main".into(),
                exclude: vec![],
                path: Some("f2.txt".into()),
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(path.count, 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn commit_details_list_parents_and_containing_references() {
    let f = fixture();
    let ids = linear(&f, 4);
    f.repo.set_reference("refs/heads/topic", ids[1]).unwrap();
    f.repo.set_reference("refs/tags/v1", ids[2]).unwrap();
    f.repo.test_annotated_tag("v2", "main", "release two").unwrap();
    let s = &f.storage;
    let d = s
        .commit_details(
            1,
            GetCommit {
                rev: ids[1].to_hex(),
                contain_limit: 10,
                contain_scan: 100,
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(d.commit.id, ids[1]);
    assert_eq!(d.parents.len(), 1);
    assert_eq!(d.parents[0].id, ids[0]);
    assert_eq!(d.parents[0].summary, "commit 0");
    let names: Vec<_> = d.containing.iter().map(|r| (r.kind, r.name.as_str())).collect();
    assert_eq!(
        names,
        [
            (RefKind::Branch, "main"),
            (RefKind::Branch, "topic"),
            (RefKind::Tag, "v1"),
            (RefKind::Tag, "v2")
        ]
    );
    assert!(!d.containing_truncated);
    let last = s
        .commit_details(
            1,
            GetCommit {
                rev: "main".into(),
                contain_limit: 10,
                contain_scan: 100,
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(
        last.containing
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["main", "v2"]
    );
    let capped = s
        .commit_details(
            1,
            GetCommit {
                rev: ids[0].to_hex(),
                contain_limit: 2,
                contain_scan: 100,
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(capped.containing.len(), 2);
    assert!(capped.containing_truncated);
    let scanned = s
        .commit_details(
            1,
            GetCommit {
                rev: ids[0].to_hex(),
                contain_limit: 10,
                contain_scan: 1,
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(scanned.containing_truncated);
    let root = s
        .commit_details(
            1,
            GetCommit {
                rev: ids[0].to_hex(),
                contain_limit: 0,
                contain_scan: 0,
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(root.parents.is_empty() && root.containing.is_empty());
    let heads = s
        .commit_heads(1, vec![ids[2].to_hex(), "f".repeat(40), ids[0].to_hex()], LONG)
        .await
        .unwrap();
    assert_eq!(
        heads.iter().map(|h| h.summary.as_str()).collect::<Vec<_>>(),
        ["commit 2", "commit 0"]
    );
}

fn blame_request(rev: &str, path: &str) -> Blame {
    Blame {
        rev: rev.into(),
        path: path.into(),
        start: 0,
        end: 0,
        ignore_revs: vec![],
        ignore_revs_file: None,
        ignore_whitespace: false,
        detect_moves: false,
        first_parent: false,
        max_bytes: 1 << 20,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blame_names_the_commit_of_every_line_and_honours_ranges() {
    let f = fixture();
    let c1 = f
        .repo
        .test_commit("main", &[TestEdit::file("a.txt", "one\ntwo\nthree\n")], "c1", T)
        .unwrap();
    let c2 = f
        .repo
        .test_commit(
            "main",
            &[TestEdit::file("a.txt", "one\nTWO\nthree\nfour\n")],
            "c2",
            T + 10,
        )
        .unwrap();
    let s = &f.storage;
    let all = s.blame(1, blame_request("main", "a.txt"), LONG).await.unwrap();
    assert_eq!(all.total_lines, 4);
    assert_eq!(all.range, Some((1, 4)));
    assert_eq!(all.text, ["one", "TWO", "three", "four"]);
    let by: Vec<(usize, usize, ObjectId)> = all.hunks.iter().map(|h| (h.start, h.lines, h.commit)).collect();
    assert_eq!(by, [(1, 1, c1), (2, 1, c2), (3, 1, c1), (4, 1, c2)]);
    assert!(all.hunks[0].boundary);
    assert_eq!(all.commits.len(), 2);
    assert_eq!(all.commits[0].summary, "c1");

    let part = s
        .blame(
            1,
            Blame {
                start: 2,
                end: 3,
                ..blame_request("main", "a.txt")
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(part.range, Some((2, 3)));
    assert_eq!(part.text, ["TWO", "three"]);
    assert_eq!(part.hunks.len(), 2);
    assert_eq!(part.hunks[0].start, 2);
    let clamped = s
        .blame(
            1,
            Blame {
                start: 3,
                end: 99,
                ..blame_request("main", "a.txt")
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(clamped.range, Some((3, 4)));
    assert!(matches!(
        s.blame(
            1,
            Blame {
                start: 9,
                ..blame_request("main", "a.txt")
            },
            LONG
        )
        .await,
        Err(GitError::LineRange)
    ));
    assert!(matches!(
        s.blame(1, blame_request("main", "nope.txt"), LONG).await,
        Err(GitError::PathNotFound)
    ));
    assert!(matches!(
        s.blame(1, blame_request("main", ""), LONG).await,
        Err(GitError::NotAFile)
    ));
    assert!(matches!(
        s.blame(
            1,
            Blame {
                max_bytes: 3,
                ..blame_request("main", "a.txt")
            },
            LONG
        )
        .await,
        Err(GitError::TooLarge)
    ));
    // The older revision.
    let old = s
        .blame(1, blame_request(&c1.to_hex(), "a.txt"), LONG)
        .await
        .unwrap();
    assert_eq!(old.total_lines, 3);
    assert!(old.hunks.iter().all(|h| h.commit == c1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blame_looks_through_ignored_revisions() {
    let f = fixture();
    let c1 = f
        .repo
        .test_commit(
            "main",
            &[TestEdit::file("a.txt", "alpha\nbeta\n")],
            "real work",
            T,
        )
        .unwrap();
    // A formatting commit that changes every line.
    let c2 = f
        .repo
        .test_commit(
            "main",
            &[TestEdit::file("a.txt", "ALPHA\nBETA\n")],
            "reformat",
            T + 10,
        )
        .unwrap();
    let c3 = f
        .repo
        .test_commit(
            "main",
            &[TestEdit::file(
                ".git-blame-ignore-revs",
                format!("# formatting\n{}  # the reformat\n\n", c2.to_hex()),
            )],
            "ignore file",
            T + 20,
        )
        .unwrap();
    let s = &f.storage;
    let plain = s.blame(1, blame_request("main", "a.txt"), LONG).await.unwrap();
    assert!(plain.hunks.iter().all(|h| h.commit == c2));
    let with_file = s
        .blame(
            1,
            Blame {
                ignore_revs_file: Some(".git-blame-ignore-revs".into()),
                ..blame_request("main", "a.txt")
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(with_file.ignored_revs, 1);
    assert!(
        with_file
            .hunks
            .iter()
            .all(|h| h.commit == c3 || h.commit == c1 || h.ignored || h.unblamable)
    );
    assert!(
        with_file.hunks.iter().all(|h| h.commit != c2),
        "the ignored commit is not blamed: {:?}",
        with_file.hunks
    );
    let with_list = s
        .blame(
            1,
            Blame {
                ignore_revs: vec![c2.to_hex()],
                ..blame_request("main", "a.txt")
            },
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(with_list.hunks, with_file.hunks);
    assert!(matches!(
        s.blame(
            1,
            Blame {
                ignore_revs_file: Some("a.txt".into()),
                ..blame_request("main", "a.txt")
            },
            LONG
        )
        .await,
        Err(GitError::InvalidIgnoreRevs)
    ));
    assert!(matches!(
        s.blame(
            1,
            Blame {
                ignore_revs_file: Some("missing".into()),
                ..blame_request("main", "a.txt")
            },
            LONG
        )
        .await,
        Err(GitError::InvalidIgnoreRevs)
    ));
}
