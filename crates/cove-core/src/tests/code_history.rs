//! The history services (E07.3): the log with resumable cursors, commit details, cached counts and blame.

use cove_git::code::TestEdit;
use cove_git::{GitRepo, repo_path};

use super::repos::{Fixture, user};
use crate::code::{
    self, BlameFile, ContainingKind, CountCommits, GetCommit, ListCommits, MAX_BLAME_LINES, MAX_LOG_PAGE,
};
use crate::repos::{RepoRef, Visibility};
use crate::{Actor, Cursor, Error, PageRequest, codes};

const T: i64 = 1_767_225_600;

/// 40 commits on `main`; commit `i` has date `T + i`, touches `f{i % 4}.txt` and `all.txt` is rewritten
/// every 10th commit.
async fn repo_with_history(
    f: &Fixture,
    name: &str,
    visibility: Visibility,
) -> (RepoRef, GitRepo, Vec<String>, Vec<cove_git::ObjectId>) {
    let repo = f.create(f.alice, name, visibility).await;
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    let mut ids = Vec::new();
    let mut oids = Vec::new();
    for i in 0..40 {
        let mut edits = vec![TestEdit::file(&format!("f{}.txt", i % 4), format!("v{i}\n"))];
        if i % 10 == 0 {
            edits.push(TestEdit::file("all.txt", format!("all {i}\n")));
        }
        let id = git
            .test_commit("main", &edits, &format!("commit {i}\n\nDetails of {i}."), T + i)
            .unwrap();
        ids.push(id.to_hex());
        oids.push(id);
    }
    (RepoRef::Id(repo.id), git, ids, oids)
}

fn alice(f: &Fixture) -> Actor {
    user(f.alice, false)
}

async fn all_pages(f: &Fixture, mut input: ListCommits, size: u32) -> Vec<String> {
    let mut out = Vec::new();
    input.page = PageRequest::first().with_limit(size);
    loop {
        let page = code::list_commits(f.ctx(), &alice(f), input.clone())
            .await
            .unwrap();
        out.extend(page.commits.items.iter().map(|c| c.id.clone()));
        match page.commits.next_cursor {
            Some(cursor) => input.page = PageRequest::after(cursor).with_limit(size),
            None => return out,
        }
    }
}

#[tokio::test]
async fn private_repositories_are_not_found_by_the_history_services() {
    let f = Fixture::new().await;
    let (repo, _git, _ids, _) = repo_with_history(&f, "secret", Visibility::Private).await;
    for actor in [Actor::Anonymous, user(f.bob, false)] {
        let list = code::list_commits(f.ctx(), &actor, ListCommits::new(repo.clone(), None)).await;
        assert_eq!(list.unwrap_err(), Error::NotFound);
        let get = GetCommit {
            repo: repo.clone(),
            rev: None,
            containing: true,
        };
        assert_eq!(
            code::get_commit(f.ctx(), &actor, get).await.unwrap_err(),
            Error::NotFound
        );
        let count = CountCommits {
            repo: repo.clone(),
            rev: None,
            exclude: vec![],
            path: None,
        };
        assert_eq!(
            code::count_commits(f.ctx(), &actor, count).await.unwrap_err(),
            Error::NotFound
        );
        let blame = BlameFile::new(repo.clone(), None, "all.txt");
        assert_eq!(
            code::blame_file(f.ctx(), &actor, blame).await.unwrap_err(),
            Error::NotFound
        );
    }
}

#[tokio::test]
async fn the_log_pages_with_cursors_filters_and_totals() {
    let f = Fixture::new().await;
    let (repo, _git, ids, _) = repo_with_history(&f, "demo", Visibility::Private).await;
    let ctx = f.ctx();
    let a = alice(&f);
    let newest_first: Vec<String> = ids.iter().rev().cloned().collect();

    let first = code::list_commits(ctx, &a, ListCommits::new(repo.clone(), Some("main".into())))
        .await
        .unwrap();
    assert_eq!(first.start, ids[39]);
    assert_eq!(first.commits.items.len(), 30);
    assert_eq!(first.commits.items[0].summary, "commit 39");
    assert_eq!(
        first.commits.items[0].message, None,
        "lists carry the summary only"
    );
    assert_eq!(first.commits.items[0].parents, [ids[38].clone()]);
    assert!(first.total.is_none());

    let input = ListCommits::new(repo.clone(), Some("main".into()));
    for size in [1, 7, 40, 100] {
        let got = all_pages(&f, input.clone(), size).await;
        assert_eq!(got, newest_first, "page size {size}");
    }
    // The size is capped.
    let big = code::list_commits(
        ctx,
        &a,
        ListCommits {
            page: PageRequest::first().with_limit(10_000),
            ..input.clone()
        },
    )
    .await
    .unwrap();
    assert_eq!(big.commits.items.len(), 40.min(MAX_LOG_PAGE as usize));

    // Path filter: f1.txt changes in commits 1, 5, 9, ...
    let by_path = ListCommits {
        path: Some("f1.txt".into()),
        ..input.clone()
    };
    let want: Vec<String> = (0..40)
        .filter(|i| i % 4 == 1)
        .rev()
        .map(|i| ids[i].clone())
        .collect();
    assert_eq!(all_pages(&f, by_path.clone(), 3).await, want);

    // A range, a message filter and a total.
    let ranged = ListCommits {
        exclude: vec![ids[29].clone()],
        with_total: true,
        ..input.clone()
    };
    let page = code::list_commits(ctx, &a, ranged.clone()).await.unwrap();
    assert_eq!(page.commits.items.len(), 10);
    assert_eq!(page.total.map(|t| (t.count, t.cached)), Some((10, false)));
    let by_message = ListCommits {
        message: Some("details of 3".into()),
        ..input.clone()
    };
    // 3, 30..=39
    assert_eq!(all_pages(&f, by_message, 4).await.len(), 11);
    let by_author = ListCommits {
        author: Some("test@cove".into()),
        ..input.clone()
    };
    assert_eq!(all_pages(&f, by_author, 50).await.len(), 40);

    // Totals are cached per commit (and path).
    let counted = ListCommits {
        with_total: true,
        page: PageRequest::first().with_limit(1),
        ..input.clone()
    };
    let one = code::list_commits(ctx, &a, counted.clone()).await.unwrap();
    assert_eq!(one.total.map(|t| (t.count, t.cached)), Some((40, false)));
    let two = code::list_commits(ctx, &a, counted).await.unwrap();
    assert_eq!(two.total.map(|t| (t.count, t.cached)), Some((40, true)));
    let rows = cove_store::commit_counts::rows(ctx.store().reader())
        .await
        .unwrap();
    assert!(rows >= 1);
}

#[tokio::test]
async fn cursors_belong_to_their_request_and_mistakes_are_invalid_fields() {
    let f = Fixture::new().await;
    let (repo, _git, _ids, _) = repo_with_history(&f, "demo", Visibility::Private).await;
    let ctx = f.ctx();
    let a = alice(&f);
    let first = code::list_commits(
        ctx,
        &a,
        ListCommits {
            page: PageRequest::first().with_limit(5),
            ..ListCommits::new(repo.clone(), None)
        },
    )
    .await
    .unwrap();
    let cursor = first.commits.next_cursor.unwrap();
    let with = |change: &dyn Fn(&mut ListCommits)| {
        let mut input = ListCommits::new(repo.clone(), None);
        input.page = PageRequest::after(cursor.clone());
        change(&mut input);
        input
    };
    let invalid = |field: &str, code: &'static str| Error::invalid(field.to_owned(), code);
    for changed in [
        with(&|i| i.path = Some("f1.txt".into())),
        with(&|i| i.message = Some("x".into())),
        with(&|i| i.first_parent = true),
        with(&|i| i.rev = Some("v1".into())),
    ] {
        assert_eq!(
            code::list_commits(ctx, &a, changed).await.unwrap_err(),
            invalid("cursor", codes::INVALID)
        );
    }
    let garbage = ListCommits {
        page: PageRequest::after(Cursor::from("not-a-cursor".to_owned())),
        ..ListCommits::new(repo.clone(), None)
    };
    assert_eq!(
        code::list_commits(ctx, &a, garbage).await.unwrap_err(),
        invalid("cursor", codes::INVALID)
    );
    let same = with(&|_| {});
    assert!(code::list_commits(ctx, &a, same).await.is_ok());

    let bad_rev = ListCommits::new(repo.clone(), Some("nope".into()));
    assert_eq!(
        code::list_commits(ctx, &a, bad_rev).await.unwrap_err(),
        invalid("revision", codes::UNKNOWN)
    );
    let bad_path = ListCommits {
        path: Some("../x".into()),
        ..ListCommits::new(repo.clone(), None)
    };
    assert_eq!(
        code::list_commits(ctx, &a, bad_path).await.unwrap_err(),
        invalid("path", codes::INVALID)
    );
    let follow_all = ListCommits {
        follow: true,
        ..ListCommits::new(repo.clone(), None)
    };
    assert_eq!(
        code::list_commits(ctx, &a, follow_all).await.unwrap_err(),
        invalid("path", codes::REQUIRED)
    );
    let long = ListCommits {
        author: Some("x".repeat(300)),
        ..ListCommits::new(repo.clone(), None)
    };
    assert_eq!(
        code::list_commits(ctx, &a, long).await.unwrap_err(),
        invalid("author", codes::TOO_LONG)
    );
    let too_many = ListCommits {
        exclude: vec!["main".into(); 9],
        ..ListCommits::new(repo.clone(), None)
    };
    assert_eq!(
        code::list_commits(ctx, &a, too_many).await.unwrap_err(),
        invalid("exclude", codes::TOO_LONG)
    );
}

#[tokio::test]
async fn commits_are_read_with_message_parents_and_containing_references() {
    let f = Fixture::new().await;
    let (repo, git, ids, oids) = repo_with_history(&f, "demo", Visibility::Public).await;
    git.set_reference("refs/heads/topic", oids[10]).unwrap();
    let d = code::get_commit(
        f.ctx(),
        &Actor::Anonymous,
        GetCommit {
            repo: repo.clone(),
            rev: Some(ids[10].clone()),
            containing: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(d.commit.id, ids[10]);
    assert_eq!(d.commit.message.as_deref(), Some("commit 10\n\nDetails of 10."));
    assert!(!d.message_truncated);
    assert_eq!(d.parents.len(), 1);
    assert_eq!(d.parents[0].id, ids[9]);
    let names: Vec<_> = d.containing.iter().map(|r| (r.kind, r.name.as_str())).collect();
    assert_eq!(
        names,
        [
            (ContainingKind::Branch, "main"),
            (ContainingKind::Branch, "topic")
        ]
    );
    let plain = code::get_commit(
        f.ctx(),
        &Actor::Anonymous,
        GetCommit {
            repo: repo.clone(),
            rev: None,
            containing: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(plain.commit.id, ids[39]);
    assert!(plain.containing.is_empty());
}

#[tokio::test]
async fn counts_are_cached_per_commit_and_path() {
    let f = Fixture::new().await;
    let (repo, git, ids, _) = repo_with_history(&f, "demo", Visibility::Public).await;
    let ctx = f.ctx();
    let count = |path: Option<&str>, exclude: Vec<String>| CountCommits {
        repo: repo.clone(),
        rev: Some("main".into()),
        exclude,
        path: path.map(str::to_owned),
    };
    let calls = || ctx.repos().executor().stats().calls;
    let a = code::count_commits(ctx, &Actor::Anonymous, count(None, vec![]))
        .await
        .unwrap();
    assert_eq!(
        (a.count, a.cached, a.commit.as_str()),
        (Some(40), false, ids[39].as_str())
    );
    let before = calls();
    let b = code::count_commits(ctx, &Actor::Anonymous, count(None, vec![]))
        .await
        .unwrap();
    assert_eq!((b.count, b.cached), (Some(40), true));
    // Only the revision was resolved again; no walk.
    assert_eq!(calls() - before, 1);
    let p = code::count_commits(ctx, &Actor::Anonymous, count(Some("all.txt"), vec![]))
        .await
        .unwrap();
    assert_eq!(p.count, Some(4));
    let r = code::count_commits(ctx, &Actor::Anonymous, count(None, vec![ids[19].clone()]))
        .await
        .unwrap();
    assert_eq!((r.count, r.cached), (Some(20), false));
    let r2 = code::count_commits(ctx, &Actor::Anonymous, count(None, vec![ids[19].clone()]))
        .await
        .unwrap();
    assert!(!r2.cached, "ranges are not cached");
    // A new commit is a new key.
    git.test_commit("main", &[TestEdit::file("n", "1")], "new", T + 500)
        .unwrap();
    let c = code::count_commits(ctx, &Actor::Anonymous, count(None, vec![]))
        .await
        .unwrap();
    assert_eq!((c.count, c.cached), (Some(41), false));
}

#[tokio::test]
async fn blame_pages_by_lines_and_reports_mistakes() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "blame", Visibility::Public).await;
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    let repo = RepoRef::Id(repo.id);
    let text = |n: usize, tag: &str| -> String { (1..=n).map(|i| format!("line {i} {tag}\n")).collect() };
    let c1 = git
        .test_commit("main", &[TestEdit::file("big.txt", text(500, "a"))], "c1", T)
        .unwrap();
    let mut edited = text(500, "a");
    edited = edited.replacen("line 250 a", "line 250 CHANGED", 1);
    let c2 = git
        .test_commit("main", &[TestEdit::file("big.txt", edited)], "c2", T + 10)
        .unwrap();
    let ctx = f.ctx();
    let anon = Actor::Anonymous;

    let first = code::blame_file(ctx, &anon, BlameFile::new(repo.clone(), None, "big.txt"))
        .await
        .unwrap();
    assert_eq!(first.total_lines, 500);
    assert_eq!(first.range, Some((1, 200)));
    assert_eq!(first.lines.len(), 200);
    assert_eq!(first.lines[0].text, "line 1 a");
    assert_eq!(first.next_line, Some(201));
    assert_eq!(first.hunks.len(), 1);
    assert_eq!(first.hunks[0].commit, c1.to_hex());
    assert_eq!(first.commits[0].summary, "c1");

    let more = code::blame_file(
        ctx,
        &anon,
        BlameFile {
            start_line: Some(201),
            end_line: Some(300),
            ..BlameFile::new(repo.clone(), None, "big.txt")
        },
    )
    .await
    .unwrap();
    assert_eq!(more.range, Some((201, 300)));
    assert_eq!(more.next_line, None);
    let by: Vec<_> = more
        .hunks
        .iter()
        .map(|h| (h.start_line, h.lines, h.commit.clone()))
        .collect();
    assert_eq!(
        by,
        [
            (201, 49, c1.to_hex()),
            (250, 1, c2.to_hex()),
            (251, 50, c1.to_hex())
        ]
    );
    assert_eq!(more.commits.len(), 2);

    let capped = code::blame_file(
        ctx,
        &anon,
        BlameFile {
            end_line: Some(100_000),
            ..BlameFile::new(repo.clone(), None, "big.txt")
        },
    )
    .await
    .unwrap();
    assert_eq!(capped.range, Some((1, 500.min(MAX_BLAME_LINES))));
    assert_eq!(capped.next_line, None);

    let invalid = |field: &str, code: &'static str| Error::invalid(field.to_owned(), code);
    let bad = |change: &dyn Fn(&mut BlameFile)| {
        let mut input = BlameFile::new(repo.clone(), None, "big.txt");
        change(&mut input);
        input
    };
    let cases: [(BlameFile, Error); 7] = [
        (
            bad(&|i| i.path = "missing.txt".into()),
            invalid("path", codes::UNKNOWN),
        ),
        (bad(&|i| i.path = String::new()), invalid("path", codes::REQUIRED)),
        (
            bad(&|i| i.start_line = Some(0)),
            invalid("start_line", codes::OUT_OF_RANGE),
        ),
        (
            bad(&|i| i.start_line = Some(9999)),
            invalid("start_line", codes::OUT_OF_RANGE),
        ),
        (
            bad(&|i| {
                i.start_line = Some(5);
                i.end_line = Some(2);
            }),
            invalid("end_line", codes::OUT_OF_RANGE),
        ),
        (
            bad(&|i| i.ignore_revs_file = Some("nope".into())),
            invalid("ignore_revs", codes::INVALID),
        ),
        (
            bad(&|i| i.rev = Some("nope".into())),
            invalid("revision", codes::UNKNOWN),
        ),
    ];
    for (input, want) in cases {
        assert_eq!(code::blame_file(ctx, &anon, input).await.unwrap_err(), want);
    }
}
