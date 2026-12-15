//! The diff services (E07.4): permission checks, validation, cursors tied to their commits, comparisons.

use cove_git::code::TestEdit;
use cove_git::{GitRepo, repo_path};

use super::repos::{Fixture, user};
use crate::code::{
    self, Compare, CompareMode, DiffDetail, DiffView, FileStatus, GetDiff, LineKind, Whitespace,
};
use crate::repos::{RepoRef, Visibility};
use crate::{Actor, Cursor, Error, PageRequest, codes};

const T: i64 = 1_767_225_600;

async fn repo(f: &Fixture, name: &str, visibility: Visibility) -> (RepoRef, GitRepo) {
    let repo = f.create(f.alice, name, visibility).await;
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    (RepoRef::Id(repo.id), git)
}

fn invalid(field: &str, code: &'static str) -> Error {
    Error::invalid(field.to_owned(), code)
}

/// `n` numbered files, then every file rewritten.
fn two_commits(git: &GitRepo, n: usize) -> (cove_git::ObjectId, cove_git::ObjectId) {
    let make = |tag: &str| -> Vec<TestEdit> {
        (0..n)
            .map(|i| TestEdit::file(&format!("src/f{i:03}.txt"), format!("{tag} {i}\nsecond line\n")))
            .collect()
    };
    let a = git.test_commit("main", &make("one"), "one", T).unwrap();
    let b = git.test_commit("main", &make("two"), "two", T + 1).unwrap();
    (a, b)
}

#[tokio::test]
async fn private_repositories_are_not_found_by_the_diff_services() {
    let f = Fixture::new().await;
    let (repo, git) = repo(&f, "secret", Visibility::Private).await;
    two_commits(&git, 2);
    for actor in [Actor::Anonymous, user(f.bob, false)] {
        let get = GetDiff {
            repo: repo.clone(),
            rev: None,
            parent: None,
            view: DiffView::default(),
        };
        assert_eq!(
            code::get_diff(f.ctx(), &actor, get).await.unwrap_err(),
            Error::NotFound
        );
        let compare = Compare {
            repo: repo.clone(),
            base: "main".into(),
            head: None,
            mode: CompareMode::ThreeDot,
            view: DiffView::default(),
            commits: None,
            with_counts: false,
        };
        assert_eq!(
            code::compare(f.ctx(), &actor, compare).await.unwrap_err(),
            Error::NotFound
        );
    }
}

#[tokio::test]
async fn a_commit_diff_pages_by_files_and_the_cursor_is_tied_to_the_commits() {
    let f = Fixture::new().await;
    let (repo, git) = repo(&f, "demo", Visibility::Public).await;
    let (a, b) = two_commits(&git, 25);
    let ctx = f.ctx();
    let actor = Actor::Anonymous;
    let view = |files: u32| DiffView {
        files: Some(files),
        ..DiffView::default()
    };
    let first = code::get_diff(
        ctx,
        &actor,
        GetDiff {
            repo: repo.clone(),
            rev: Some("main".into()),
            parent: None,
            view: view(10),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (first.old.as_deref(), first.new.as_str()),
        (Some(a.to_hex().as_str()), b.to_hex().as_str())
    );
    assert_eq!(first.files.items.len(), 10);
    let totals = first.totals.clone().unwrap();
    assert_eq!(
        (totals.files, totals.modified, totals.insertions, totals.deletions),
        (25, 25, 25, 25)
    );
    assert!(totals.complete);
    assert!(
        first
            .files
            .items
            .iter()
            .all(|f| f.hunks.is_none() && f.status == FileStatus::Modified)
    );
    assert_eq!(first.files.items[0].path, "src/f000.txt");

    // The branch moves while the client reads: the next page still reads the same commits.
    git.test_commit(
        "main",
        &[TestEdit::file("src/f024.txt", "moved\n")],
        "three",
        T + 2,
    )
    .unwrap();
    let mut got = first
        .files
        .items
        .iter()
        .map(|f| f.path.clone())
        .collect::<Vec<_>>();
    let mut cursor = first.files.next_cursor.clone();
    while let Some(c) = cursor {
        let next = code::get_diff(
            ctx,
            &actor,
            GetDiff {
                repo: repo.clone(),
                rev: Some("main".into()),
                parent: None,
                view: DiffView {
                    cursor: Some(c),
                    ..view(10)
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(next.new, b.to_hex());
        got.extend(next.files.items.iter().map(|f| f.path.clone()));
        cursor = next.files.next_cursor;
    }
    assert_eq!(got.len(), 25);
    assert!(got.windows(2).all(|w| w[0] < w[1]));
    // The new tip really is another diff.
    let moved = code::get_diff(
        ctx,
        &actor,
        GetDiff {
            repo: repo.clone(),
            rev: None,
            parent: None,
            view: DiffView::default(),
        },
    )
    .await
    .unwrap();
    assert_eq!(moved.files.items.len(), 1);
}

#[tokio::test]
async fn hunks_and_line_budgets_are_paged_and_validated() {
    let f = Fixture::new().await;
    let (repo, git) = repo(&f, "demo", Visibility::Public).await;
    let body: String = (1..=200).map(|i| format!("line {i}\n")).collect();
    git.test_commit(
        "main",
        &[
            TestEdit::file("big.txt", &body),
            TestEdit::file("small.txt", "a\nhello world\n"),
        ],
        "one",
        T,
    )
    .unwrap();
    let mut lines: Vec<String> = body.lines().map(str::to_owned).collect();
    for i in 0..10 {
        lines[i * 20 + 5] = format!("changed {i}");
    }
    git.test_commit(
        "main",
        &[
            TestEdit::file("big.txt", lines.join("\n") + "\n"),
            TestEdit::file("small.txt", "a\nhello World\n"),
        ],
        "two",
        T + 1,
    )
    .unwrap();
    let ctx = f.ctx();
    let actor = Actor::Anonymous;
    let read = |view: DiffView| GetDiff {
        repo: repo.clone(),
        rev: None,
        parent: None,
        view,
    };
    let hunks = DiffView {
        detail: DiffDetail::IntraLine,
        max_lines: Some(30),
        ..DiffView::default()
    };
    let mut indexes = Vec::new();
    let mut view = hunks.clone();
    let mut pages = 0;
    loop {
        let page = code::get_diff(ctx, &actor, read(view.clone())).await.unwrap();
        pages += 1;
        for file in &page.files.items {
            if file.path == "big.txt" {
                indexes.extend(file.hunks.as_ref().unwrap().iter().map(|h| h.index));
                assert_eq!(file.hunk_count, Some(10));
            } else {
                let hunk = &file.hunks.as_ref().unwrap()[0];
                let del = hunk.lines.iter().find(|l| l.kind == LineKind::Deletion).unwrap();
                assert_eq!(
                    (del.text.as_str(), del.changes.clone()),
                    ("hello world", vec![(6, 7)])
                );
            }
        }
        match page.files.next_cursor {
            Some(c) => view.cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(indexes, (0..10).collect::<Vec<_>>());
    assert!(pages >= 3);

    // The options of a cursor are those of its first request.
    let first = code::get_diff(ctx, &actor, read(hunks.clone())).await.unwrap();
    let cursor = first.files.next_cursor.unwrap();
    let changed = DiffView {
        cursor: Some(cursor.clone()),
        whitespace: Whitespace::IgnoreAll,
        ..hunks.clone()
    };
    assert_eq!(
        code::get_diff(ctx, &actor, read(changed)).await.unwrap_err(),
        invalid("cursor", codes::INVALID)
    );
    let garbage = DiffView {
        cursor: Some(Cursor::from("nonsense".to_owned())),
        ..hunks.clone()
    };
    assert_eq!(
        code::get_diff(ctx, &actor, read(garbage)).await.unwrap_err(),
        invalid("cursor", codes::INVALID)
    );

    let bad_paths = DiffView {
        paths: vec!["../x".into()],
        ..DiffView::default()
    };
    assert_eq!(
        code::get_diff(ctx, &actor, read(bad_paths)).await.unwrap_err(),
        invalid("paths", codes::INVALID)
    );
    let many = DiffView {
        paths: vec!["a".into(); 21],
        ..DiffView::default()
    };
    assert_eq!(
        code::get_diff(ctx, &actor, read(many)).await.unwrap_err(),
        invalid("paths", codes::TOO_LONG)
    );
    let parent = GetDiff {
        parent: Some(2),
        ..read(DiffView::default())
    };
    assert_eq!(
        code::get_diff(ctx, &actor, parent).await.unwrap_err(),
        invalid("parent", codes::OUT_OF_RANGE)
    );
    let rev = GetDiff {
        rev: Some("nope".into()),
        ..read(DiffView::default())
    };
    assert_eq!(
        code::get_diff(ctx, &actor, rev).await.unwrap_err(),
        invalid("revision", codes::UNKNOWN)
    );
    // Big limits are capped, the root commit has the empty tree as its parent.
    let root = GetDiff {
        rev: Some("main~0".into()),
        ..read(DiffView::default())
    };
    assert!(
        code::get_diff(ctx, &actor, root).await.is_err(),
        "expressions are not evaluated"
    );
    let capped = DiffView {
        files: Some(100_000),
        max_lines: Some(100_000_000),
        context: Some(1_000),
        ..DiffView::default()
    };
    assert!(code::get_diff(ctx, &actor, read(capped)).await.is_ok());
}

#[tokio::test]
async fn comparisons_have_two_and_three_dot_semantics_commits_and_counts() {
    let f = Fixture::new().await;
    let (repo, git) = repo(&f, "demo", Visibility::Public).await;
    let base = git
        .test_commit("main", &[TestEdit::file("a", "base\n")], "base", T)
        .unwrap();
    git.set_reference("refs/heads/topic", base).unwrap();
    git.test_commit("topic", &[TestEdit::file("t1", "1\n")], "topic one", T + 10)
        .unwrap();
    git.test_commit("topic", &[TestEdit::file("t2", "2\n")], "topic two", T + 11)
        .unwrap();
    let main_tip = git
        .test_commit("main", &[TestEdit::file("m1", "m\n")], "main one", T + 20)
        .unwrap();
    let ctx = f.ctx();
    let actor = Actor::Anonymous;
    let compare = |mode| Compare {
        repo: repo.clone(),
        base: "main".into(),
        head: Some("topic".into()),
        mode,
        view: DiffView::default(),
        commits: None,
        with_counts: true,
    };
    let three = code::compare(ctx, &actor, compare(CompareMode::ThreeDot))
        .await
        .unwrap();
    assert_eq!(three.merge_base.as_deref(), Some(base.to_hex().as_str()));
    assert_eq!((three.ahead, three.behind), (Some(2), Some(1)));
    assert_eq!(
        three
            .commits
            .items
            .iter()
            .map(|c| c.summary.as_str())
            .collect::<Vec<_>>(),
        ["topic two", "topic one"]
    );
    assert_eq!(three.base.name, "main");
    assert_eq!(three.head.name, "topic");
    let paths = |c: &code::Comparison| {
        c.diff
            .files
            .items
            .iter()
            .map(|f| f.path.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(paths(&three), ["t1", "t2"]);
    assert_eq!(three.diff.old.as_deref(), Some(base.to_hex().as_str()));

    let two = code::compare(ctx, &actor, compare(CompareMode::TwoDot))
        .await
        .unwrap();
    assert_eq!(paths(&two), ["m1", "t1", "t2"]);
    assert_eq!(two.diff.files.items[0].status, FileStatus::Deleted);
    assert_eq!(
        two.merge_base.as_deref(),
        Some(base.to_hex().as_str()),
        "the merge base is told in both forms"
    );
    assert_eq!(two.commits.items.len(), 2);

    // The commit list pages with list_commits (rev: head, exclude: [base]).
    let few = code::compare(
        ctx,
        &actor,
        Compare {
            commits: Some(1),
            with_counts: false,
            ..compare(CompareMode::ThreeDot)
        },
    )
    .await
    .unwrap();
    assert_eq!(few.commits.items.len(), 1);
    assert_eq!((few.ahead, few.behind), (None, None));
    let rest = code::list_commits(
        ctx,
        &actor,
        code::ListCommits {
            exclude: vec!["main".into()],
            page: PageRequest::after(few.commits.next_cursor.unwrap()),
            ..code::ListCommits::new(repo.clone(), Some("topic".into()))
        },
    )
    .await
    .unwrap();
    assert_eq!(rest.commits.items.len(), 1);
    assert_eq!(rest.commits.items[0].summary, "topic one");

    let nothing = code::compare(
        ctx,
        &actor,
        Compare {
            commits: Some(0),
            ..compare(CompareMode::ThreeDot)
        },
    )
    .await
    .unwrap();
    assert!(nothing.commits.items.is_empty());

    // Unrelated histories have no three-dot comparison, but a two-dot one.
    git.test_commit("orphan", &[TestEdit::file("o", "o\n")], "orphan", T + 30)
        .unwrap();
    let unrelated = Compare {
        head: Some("orphan".into()),
        ..compare(CompareMode::ThreeDot)
    };
    assert_eq!(
        code::compare(ctx, &actor, unrelated.clone()).await.unwrap_err(),
        invalid("base", code::codes::NO_MERGE_BASE)
    );
    let two_dots = code::compare(
        ctx,
        &actor,
        Compare {
            mode: CompareMode::TwoDot,
            ..unrelated
        },
    )
    .await
    .unwrap();
    assert_eq!(two_dots.merge_base, None);

    let bad_base = Compare {
        base: "nope".into(),
        ..compare(CompareMode::ThreeDot)
    };
    assert_eq!(
        code::compare(ctx, &actor, bad_base).await.unwrap_err(),
        invalid("base", codes::UNKNOWN)
    );
    let bad_head = Compare {
        head: Some("nope".into()),
        ..compare(CompareMode::ThreeDot)
    };
    assert_eq!(
        code::compare(ctx, &actor, bad_head).await.unwrap_err(),
        invalid("head", codes::UNKNOWN)
    );

    // Later pages of the diff keep the sides, whichever way the cursor was made.
    let paged = |cursor: Option<Cursor>| Compare {
        view: DiffView {
            files: Some(1),
            cursor,
            ..DiffView::default()
        },
        ..compare(CompareMode::ThreeDot)
    };
    let p1 = code::compare(ctx, &actor, paged(None)).await.unwrap();
    assert_eq!(p1.diff.files.items.len(), 1);
    git.test_commit("topic", &[TestEdit::file("t3", "3\n")], "topic three", T + 40)
        .unwrap();
    let p2 = code::compare(ctx, &actor, paged(p1.diff.files.next_cursor))
        .await
        .unwrap();
    assert_eq!(paths(&p2), ["t2"]);
    assert!(
        p2.diff.files.next_cursor.is_none(),
        "the moved branch is not read"
    );
    assert!(
        p2.commits.items.is_empty(),
        "the commit list belongs to the first page"
    );
    assert_eq!(p2.base.name, main_tip.to_hex());
}
