//! Unit tests of diffs and comparisons (E07.4). History is written through the library.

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

fn request(old: DiffBase, new: &str) -> DiffRequest {
    DiffRequest {
        old,
        new: new.to_owned(),
        paths: vec![],
        renames: true,
        copies: false,
        whitespace: Whitespace::Exact,
        ignore_blank_lines: false,
        context: 3,
        detail: DiffDetail::Hunks,
        after: None,
        files: 100,
        max_lines: 10_000,
        max_hunk_lines: 1000,
        totals: true,
        totals_budget: Duration::from_secs(30),
    }
}

fn numbered(n: usize, tag: &str) -> String {
    (1..=n).map(|i| format!("line {i} {tag}\n")).collect()
}

/// Two commits that cover every kind of change; returns (before, after).
fn kinds(f: &Fixture) -> (ObjectId, ObjectId) {
    let a = numbered(60, "a");
    let b: String = (0..40)
        .map(|i| format!("the quick brown fox {i} jumps over\n"))
        .collect();
    let before = f
        .repo
        .test_commit(
            "main",
            &[
                TestEdit::file("a.txt", &a),
                TestEdit::file("b.txt", &b),
                TestEdit::file("c.txt", "to be removed\n"),
                TestEdit::file("bin.dat", b"\0\x01\x02old"),
                TestEdit::file("run.sh", "#!/bin/sh\necho hi\n"),
                TestEdit::file("t.txt", "target\n"),
                TestEdit::file("same.txt", "unchanged\n"),
            ],
            "before",
            T,
        )
        .unwrap();
    let mut a2: Vec<String> = a.lines().map(str::to_owned).collect();
    a2[2] = "line 3 CHANGED".into();
    a2[50] = "line 51 CHANGED".into();
    let a2 = a2.join("\n") + "\n";
    let after = f
        .repo
        .test_commit(
            "main",
            &[
                TestEdit::file("a.txt", &a2),
                TestEdit::file("e.txt", &a2),
                TestEdit::Remove("b.txt".into()),
                TestEdit::file("sub/b2.txt", b.replace("fox 7 ", "fox seven ")),
                TestEdit::Remove("c.txt".into()),
                TestEdit::file("d.txt", "brand new\n"),
                TestEdit::file("bin.dat", b"\0\x01\x02new!"),
                TestEdit::Executable("run.sh".into(), b"#!/bin/sh\necho hi\n".to_vec()),
                TestEdit::Symlink("t.txt".into(), "a.txt".into()),
            ],
            "after",
            T + 10,
        )
        .unwrap();
    (before, after)
}

fn by_path<'a>(r: &'a DiffResult, path: &str) -> &'a DiffFile {
    r.files.iter().find(|f| f.path == path).unwrap_or_else(|| {
        panic!(
            "no {path} in {:?}",
            r.files.iter().map(|f| &f.path).collect::<Vec<_>>()
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_kind_of_change_is_described() {
    let f = fixture();
    let (before, after) = kinds(&f);
    let s = &f.storage;
    let mut req = request(DiffBase::Revision(before.to_hex()), "main");
    req.copies = true;
    let r = s.diff(1, req, LONG).await.unwrap();
    assert_eq!((r.old, r.new, r.merge_base), (Some(before), after, None));

    let a = by_path(&r, "a.txt");
    assert_eq!((a.status, a.old_path.as_deref()), (FileStatus::Modified, None));
    assert_eq!((a.insertions, a.deletions), (Some(2), Some(2)));
    assert_eq!(a.old_mode.as_deref(), Some("100644"));
    let hunks = a.hunks.as_ref().unwrap();
    assert_eq!(hunks.len(), 2, "two separate changes make two hunks");
    assert_eq!(a.hunk_count, Some(2));
    assert_eq!(
        (hunks[0].index, hunks[0].old_start, hunks[0].old_lines),
        (0, 1, 6)
    );
    let changed: Vec<_> = hunks[0]
        .lines
        .iter()
        .filter(|l| l.kind != LineKind::Context)
        .collect();
    assert_eq!(changed.len(), 2);
    assert_eq!(
        (changed[0].kind, changed[0].text.as_str()),
        (LineKind::Deletion, "line 3 a")
    );
    assert_eq!(
        (changed[1].kind, changed[1].text.as_str()),
        (LineKind::Addition, "line 3 CHANGED")
    );
    assert!(
        changed[0].changes.is_empty(),
        "no intra-line marks unless asked for"
    );

    let copied = by_path(&r, "e.txt");
    assert_eq!(copied.status, FileStatus::Copied);
    assert_eq!(copied.old_path.as_deref(), Some("a.txt"));
    assert!(copied.similarity.unwrap() > 90);

    let d = by_path(&r, "d.txt");
    assert_eq!(
        (d.status, d.old_mode.clone(), d.new_mode.as_deref()),
        (FileStatus::Added, None, Some("100644"))
    );
    assert!(d.old_id.is_none() && d.new_id.is_some());
    assert_eq!((d.insertions, d.deletions), (Some(1), Some(0)));

    let c = by_path(&r, "c.txt");
    assert_eq!((c.status, c.new_mode.clone()), (FileStatus::Deleted, None));
    assert_eq!(c.deletions, Some(1));

    let renamed = by_path(&r, "sub/b2.txt");
    assert_eq!(renamed.status, FileStatus::Renamed);
    assert_eq!(renamed.old_path.as_deref(), Some("b.txt"));
    assert!(renamed.similarity.unwrap() > 90);
    assert_eq!((renamed.insertions, renamed.deletions), (Some(1), Some(1)));

    let bin = by_path(&r, "bin.dat");
    assert!(bin.binary);
    assert_eq!((bin.insertions, bin.deletions), (None, None));
    assert!(bin.hunks.as_ref().unwrap().is_empty());

    let mode = by_path(&r, "run.sh");
    assert_eq!(mode.status, FileStatus::Modified);
    assert_eq!(
        (mode.old_mode.as_deref(), mode.new_mode.as_deref()),
        (Some("100644"), Some("100755"))
    );
    assert_eq!((mode.insertions, mode.deletions), (Some(0), Some(0)));
    assert!(mode.hunks.as_ref().unwrap().is_empty());

    let ty = by_path(&r, "t.txt");
    assert_eq!(ty.status, FileStatus::TypeChanged);
    assert_eq!(ty.new_mode.as_deref(), Some("120000"));
    assert!(r.files.iter().all(|f| f.path != "same.txt"));
    assert!(r.files.windows(2).all(|w| w[0].path <= w[1].path), "path order");

    let totals = r.totals.unwrap();
    assert_eq!(totals.files, 8);
    assert_eq!(
        (
            totals.added,
            totals.deleted,
            totals.renamed,
            totals.copied,
            totals.type_changed,
            totals.modified
        ),
        (1, 1, 1, 1, 1, 3)
    );
    assert_eq!(totals.binary_files, 1);
    assert_eq!(totals.counted_files, 8);
    assert!(totals.insertions >= 4 && totals.deletions >= 4);

    // Without copy detection `e.txt` is simply added.
    let plain = s
        .diff(1, request(DiffBase::Revision(before.to_hex()), "main"), LONG)
        .await
        .unwrap();
    assert_eq!(by_path(&plain, "e.txt").status, FileStatus::Added);
    // Without rename detection the move is a delete and an add.
    let mut no_renames = request(DiffBase::Revision(before.to_hex()), "main");
    no_renames.renames = false;
    let nr = s.diff(1, no_renames, LONG).await.unwrap();
    assert_eq!(by_path(&nr, "b.txt").status, FileStatus::Deleted);
    assert_eq!(by_path(&nr, "sub/b2.txt").status, FileStatus::Added);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_parent_form_and_the_root_commit() {
    let f = fixture();
    let (before, after) = kinds(&f);
    let s = &f.storage;
    let r = s
        .diff(1, request(DiffBase::Parent(0), &after.to_hex()), LONG)
        .await
        .unwrap();
    assert_eq!(r.old, Some(before));
    let full = s
        .diff(
            1,
            request(DiffBase::Revision(before.to_hex()), &after.to_hex()),
            LONG,
        )
        .await
        .unwrap();
    assert_eq!(r.files, full.files);
    let root = s
        .diff(1, request(DiffBase::Parent(0), &before.to_hex()), LONG)
        .await
        .unwrap();
    assert_eq!(root.old, None);
    assert_eq!(root.files.len(), 7);
    assert!(root.files.iter().all(|f| f.status == FileStatus::Added));
    assert!(matches!(
        s.diff(1, request(DiffBase::Parent(1), &after.to_hex()), LONG)
            .await,
        Err(GitError::RevisionNotFound)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stats_only_and_path_filters_and_intra_line_marks() {
    let f = fixture();
    let (before, _after) = kinds(&f);
    let s = &f.storage;
    let mut stats = request(DiffBase::Revision(before.to_hex()), "main");
    stats.detail = DiffDetail::Stats;
    let r = s.diff(1, stats.clone(), LONG).await.unwrap();
    assert!(
        r.files
            .iter()
            .all(|f| f.hunks.is_none() && f.hunk_count.is_none())
    );
    assert_eq!(by_path(&r, "a.txt").insertions, Some(2));
    assert!(by_path(&r, "bin.dat").binary);

    let mut only = stats.clone();
    only.paths = vec!["sub".into()];
    let r = s.diff(1, only, LONG).await.unwrap();
    assert_eq!(
        r.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
        ["sub/b2.txt"]
    );
    assert_eq!(r.totals.unwrap().files, 1);
    let mut globby = stats.clone();
    globby.paths = vec!["*.txt".into()];
    assert!(
        s.diff(1, globby, LONG).await.unwrap().files.is_empty(),
        "paths are literal"
    );
    let mut bad = stats;
    bad.paths = vec!["../x".into()];
    assert!(matches!(s.diff(1, bad, LONG).await, Err(GitError::InvalidPath)));

    let mut words = request(DiffBase::Revision(before.to_hex()), "main");
    words.detail = DiffDetail::IntraLine;
    let r = s.diff(1, words, LONG).await.unwrap();
    let hunk = &by_path(&r, "sub/b2.txt").hunks.as_ref().unwrap()[0];
    let del = hunk.lines.iter().find(|l| l.kind == LineKind::Deletion).unwrap();
    let add = hunk.lines.iter().find(|l| l.kind == LineKind::Addition).unwrap();
    assert_eq!(del.text, "the quick brown fox 7 jumps over");
    assert_eq!(del.changes, [(20, 21)]);
    assert_eq!(add.changes, [(20, 25)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whitespace_options_hide_files_with_only_ignored_changes() {
    let f = fixture();
    let before = f
        .repo
        .test_commit(
            "main",
            &[
                TestEdit::file("ws.txt", "one two\nthree four\n"),
                TestEdit::file("real.txt", "a\nb\nc\n"),
            ],
            "before",
            T,
        )
        .unwrap();
    f.repo
        .test_commit(
            "main",
            &[
                TestEdit::file("ws.txt", "one   two  \nthree\tfour\n"),
                TestEdit::file("real.txt", "a\nB\nc\n"),
            ],
            "after",
            T + 1,
        )
        .unwrap();
    let s = &f.storage;
    let exact = s
        .diff(1, request(DiffBase::Revision(before.to_hex()), "main"), LONG)
        .await
        .unwrap();
    assert_eq!(exact.files.len(), 2);
    for mode in [Whitespace::IgnoreAll, Whitespace::IgnoreChange] {
        for detail in [DiffDetail::Stats, DiffDetail::Hunks] {
            let mut req = request(DiffBase::Revision(before.to_hex()), "main");
            req.whitespace = mode;
            req.detail = detail;
            let r = s.diff(1, req, LONG).await.unwrap();
            assert_eq!(
                r.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
                ["real.txt"],
                "{mode:?} {detail:?}"
            );
            assert_eq!(r.totals.as_ref().unwrap().files, 1, "{mode:?} {detail:?}");
        }
    }
    let mut blank = request(DiffBase::Revision(before.to_hex()), "main");
    blank.ignore_blank_lines = true;
    assert_eq!(s.diff(1, blank, LONG).await.unwrap().files.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compare_with_two_and_three_dots() {
    let f = fixture();
    let base = f
        .repo
        .test_commit("main", &[TestEdit::file("a", "base\n")], "base", T)
        .unwrap();
    f.repo.set_reference("refs/heads/topic", base).unwrap();
    let topic = f
        .repo
        .test_commit(
            "topic",
            &[TestEdit::file("topic.txt", "t\n")],
            "topic work",
            T + 10,
        )
        .unwrap();
    let main = f
        .repo
        .test_commit("main", &[TestEdit::file("main.txt", "m\n")], "main work", T + 20)
        .unwrap();
    let s = &f.storage;
    let paths = |r: &DiffResult| r.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>();

    let two = s
        .diff(1, request(DiffBase::Revision("main".into()), "topic"), LONG)
        .await
        .unwrap();
    assert_eq!((two.old, two.new, two.merge_base), (Some(main), topic, None));
    assert_eq!(paths(&two), ["main.txt", "topic.txt"]);
    assert_eq!(
        two.files[0].status,
        FileStatus::Deleted,
        "main has what topic lacks"
    );
    assert_eq!(two.files[1].status, FileStatus::Added);

    let three = s
        .diff(1, request(DiffBase::MergeBase("main".into()), "topic"), LONG)
        .await
        .unwrap();
    assert_eq!((three.old, three.merge_base), (Some(base), Some(base)));
    assert_eq!(paths(&three), ["topic.txt"], "only what topic did since the base");

    f.repo
        .test_commit("orphan", &[TestEdit::file("x", "x")], "unrelated", T)
        .unwrap();
    assert!(matches!(
        s.diff(1, request(DiffBase::MergeBase("main".into()), "orphan"), LONG)
            .await,
        Err(GitError::NoMergeBase)
    ));
    assert!(matches!(
        s.diff(1, request(DiffBase::Revision("nope".into()), "topic"), LONG)
            .await,
        Err(GitError::RevisionNotFound)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_and_hunks_page_with_positions() {
    let f = fixture();
    // 12 files, one of them with 30 separate changes (30 hunks).
    let big = numbered(300, "x");
    let mut edits: Vec<TestEdit> = (0..11)
        .map(|i| TestEdit::file(&format!("f{i:02}.txt"), "old\n"))
        .collect();
    edits.push(TestEdit::file("zbig.txt", &big));
    let before = f.repo.test_commit("main", &edits, "before", T).unwrap();
    let mut lines: Vec<String> = big.lines().map(str::to_owned).collect();
    for i in 0..30 {
        lines[i * 10 + 3] = format!("changed {i}");
    }
    let mut edits: Vec<TestEdit> = (0..11)
        .map(|i| TestEdit::file(&format!("f{i:02}.txt"), "new\n"))
        .collect();
    edits.push(TestEdit::file("zbig.txt", lines.join("\n") + "\n"));
    f.repo.test_commit("main", &edits, "after", T + 1).unwrap();
    let s = &f.storage;
    let base = request(DiffBase::Revision(before.to_hex()), "main");

    // Whole diff in one page, to compare with.
    let whole = s.diff(1, base.clone(), LONG).await.unwrap();
    assert_eq!(whole.files.len(), 12);
    assert!(whole.next.is_none());
    assert_eq!(by_path(&whole, "zbig.txt").hunk_count, Some(30));

    // By files only.
    for size in [1, 5, 12] {
        let mut got = Vec::new();
        let mut req = DiffRequest {
            files: size,
            detail: DiffDetail::Stats,
            ..base.clone()
        };
        loop {
            let page = s.diff(1, req.clone(), LONG).await.unwrap();
            assert!(page.files.len() <= size);
            assert_eq!(page.totals.as_ref().unwrap().files, 12);
            got.extend(page.files.iter().map(|f| f.path.clone()));
            match page.next {
                Some(next) => req.after = Some(next),
                None => break,
            }
        }
        let want: Vec<_> = whole.files.iter().map(|f| f.path.clone()).collect();
        assert_eq!(got, want, "file page size {size}");
    }

    // By lines: a small line budget cuts inside the big file, and the pages join up.
    let mut seen_hunks: Vec<usize> = Vec::new();
    let mut other_files = Vec::new();
    let mut req = DiffRequest {
        max_lines: 40,
        totals: false,
        ..base.clone()
    };
    let mut pages = 0;
    loop {
        let page = s.diff(1, req.clone(), LONG).await.unwrap();
        assert!(page.totals.is_none());
        pages += 1;
        assert!(pages < 100);
        for file in &page.files {
            if file.path == "zbig.txt" {
                assert_eq!(file.first_hunk, seen_hunks.len());
                for h in file.hunks.as_ref().unwrap() {
                    seen_hunks.push(h.index);
                }
            } else {
                other_files.push(file.path.clone());
            }
        }
        match page.next {
            Some(next) => req.after = Some(next),
            None => break,
        }
    }
    assert_eq!(
        seen_hunks,
        (0..30).collect::<Vec<_>>(),
        "every hunk exactly once, in order"
    );
    assert_eq!(other_files.len(), 11);
    assert!(pages > 3);

    // A position that is not in the diff.
    let bad = DiffRequest {
        after: Some(DiffPosition {
            path: "nope.txt".into(),
            hunk: 0,
        }),
        ..base
    };
    assert!(matches!(s.diff(1, bad, LONG).await, Err(GitError::InvalidCursor)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_long_hunk_is_cut_and_marked() {
    let f = fixture();
    let before = f
        .repo
        .test_commit("main", &[TestEdit::file("big.txt", numbered(10, "a"))], "b", T)
        .unwrap();
    f.repo
        .test_commit(
            "main",
            &[TestEdit::file("big.txt", numbered(500, "b"))],
            "a",
            T + 1,
        )
        .unwrap();
    let mut req = request(DiffBase::Revision(before.to_hex()), "main");
    req.max_hunk_lines = 50;
    let r = f.storage.diff(1, req, LONG).await.unwrap();
    let hunk = &r.files[0].hunks.as_ref().unwrap()[0];
    assert_eq!(hunk.lines.len(), 50);
    assert!(hunk.truncated);
    assert_eq!(r.files[0].insertions, Some(500));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn five_thousand_files_are_returned_page_by_page() {
    let f = fixture();
    let make = |tag: &str| -> Vec<TestEdit> {
        (0..5000)
            .map(|i| TestEdit::file(&format!("d{:02}/file{i:04}.txt", i % 50), format!("{tag} {i}\n")))
            .collect()
    };
    let before = f.repo.test_commit("main", &make("one"), "before", T).unwrap();
    f.repo.test_commit("main", &make("two"), "after", T + 1).unwrap();
    let s = &f.storage;
    let started = std::time::Instant::now();
    let mut req = DiffRequest {
        files: 100,
        ..request(DiffBase::Revision(before.to_hex()), "main")
    };
    req.totals = false;
    let first = s.diff(1, req.clone(), LONG).await.unwrap();
    assert_eq!(first.files.len(), 100);
    assert!(first.next.is_some());
    assert!(first.files.iter().all(|f| f.hunks.as_ref().unwrap().len() == 1));
    let calls = s.executor().stats().calls;
    let mut count = first.files.len();
    let mut next = first.next;
    while let Some(position) = next {
        req.after = Some(position);
        let page = s.diff(1, req.clone(), LONG).await.unwrap();
        assert!(page.files.len() <= 100);
        count += page.files.len();
        next = page.next;
    }
    assert_eq!(count, 5000);
    assert_eq!(
        s.executor().stats().calls - calls,
        49,
        "one library call per page"
    );
    let totals = s
        .diff(
            1,
            DiffRequest {
                files: 1,
                detail: DiffDetail::Stats,
                ..request(DiffBase::Revision(before.to_hex()), "main")
            },
            LONG,
        )
        .await
        .unwrap()
        .totals
        .unwrap();
    assert_eq!(
        (totals.files, totals.insertions, totals.deletions),
        (5000, 5000, 5000)
    );
    assert!(started.elapsed() < Duration::from_secs(60));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn totals_report_the_files_counted_when_the_budget_runs_out() {
    let f = fixture();
    let edits = |tag: &str| -> Vec<TestEdit> {
        (0..300)
            .map(|i| TestEdit::file(&format!("f{i:03}.txt"), format!("{tag}\n")))
            .collect()
    };
    let before = f.repo.test_commit("main", &edits("a"), "b", T).unwrap();
    f.repo.test_commit("main", &edits("b"), "a", T + 1).unwrap();
    let mut req = request(DiffBase::Revision(before.to_hex()), "main");
    req.detail = DiffDetail::Stats;
    req.files = 1;
    req.totals_budget = Duration::ZERO;
    let totals = f.storage.diff(1, req, LONG).await.unwrap().totals.unwrap();
    assert_eq!(totals.files, 300);
    assert!(totals.counted_files < 300, "{totals:?}");
}
