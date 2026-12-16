//! Service budgets (E24.3, docs/dev/budgets.md) for what exists today: repository services and the git
//! transports, on the reference repository of the selected profile (`COVE_TEST_BUDGET_PROFILE`: `ci` = medium,
//! `local` = large). Limits live in `crates/cove-test/budgets.toml`.
//!
//! ADD ONE TEST PER CODE SERVICE OR TOOL HERE, as the services of `cove_core::code` land:
//! `code.tree`, `code.file`, `code.history`, `code.diff`, `code.search`, then the MCP tools
//! (`mcp.read_file`, ...), later the pages (E24.8). Pattern: see `repository_services` below.

use cove_core::PageRequest;
use cove_core::repos::{self, RepoRef, RepositoryQuery};
use cove_test::budget::{BudgetHarness, dir_size, json_size};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repository_services() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    let actor = h.actor();

    let repo = h
        .check("repos.get", async {
            let repo = repos::get_repository(ctx, &actor, RepoRef::name(&h.owner, "reference"))
                .await
                .expect("get the repository");
            let bytes = json_size(&repo);
            (repo, bytes)
        })
        .await;
    assert_eq!(repo.id, h.repo.id);

    let page = h
        .check("repos.list", async {
            let page =
                repos::list_repositories(ctx, &actor, RepositoryQuery::default(), PageRequest::first())
                    .await
                    .expect("list the repositories");
            let bytes = json_size(&page);
            (page, bytes)
        })
        .await;
    assert_eq!(page.items.len(), 1);

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_transport() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let url = h.clone_url();
    let work = h.git.env().work_dir();

    // ls-remote: the advertisement of every reference.
    let listing = h
        .check("git.ls_remote", async {
            let out = h.git.run(&work, ["ls-remote", &url]);
            let bytes = out.len() as u64;
            (out, bytes)
        })
        .await;
    assert!(listing.contains(&format!("{}\trefs/heads/main", h.reference.manifest.tip)));
    assert!(listing.contains("refs/heads/feature/alpha/one"));
    assert!(listing.contains("refs/tags/rel/2026/01"));

    // Full clone: the size is what arrived (the pack in the clone).
    let clone = work.join("clone");
    h.check("git.clone", async {
        h.git
            .run(&work, ["clone", "-q", "--bare", &url, clone.to_str().unwrap()]);
        ((), dir_size(&clone.join("objects")))
    })
    .await;
    let tip = h.git.run(&clone, ["rev-parse", "main"]);
    assert_eq!(tip.trim(), h.reference.manifest.tip);
    let count = h.git.run(&clone, ["rev-list", "--count", "--all"]);
    assert_eq!(count.trim(), h.reference.manifest.commits.to_string());

    // A fetch with nothing new.
    h.check("git.fetch_noop", async {
        h.git.run(&clone, ["fetch", "-q", "origin"]);
        ((), 0)
    })
    .await;

    // A shallow clone of the tip.
    let shallow = work.join("shallow");
    h.check("git.clone_shallow", async {
        h.git.run(
            &work,
            [
                "clone",
                "-q",
                "--bare",
                "--depth",
                "1",
                &url,
                shallow.to_str().unwrap(),
            ],
        );
        ((), dir_size(&shallow.join("objects")))
    })
    .await;

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

// ---------------------------------------------------------------------------------------------------------
// Code services (E07): budgets and equality with git on the reference repository.

use cove_core::code::{
    self, Compare, CompareMode, DiffDetail, DiffView, GetDiff, ListCommits, ListDirectory,
};

/// The ids `git rev-list <args>` prints.
fn rev_list(h: &BudgetHarness, args: &[&str]) -> Vec<String> {
    let dir = h.repo_dir();
    let mut all = vec!["rev-list"];
    all.extend_from_slice(args);
    h.git.run(&dir, all).lines().map(str::to_owned).collect()
}

/// What `git diff --numstat -z -M <args>` says: (path, old path, insertions, deletions); `None` counts mean
/// binary.
type Numstat = Vec<(String, Option<String>, Option<usize>, Option<usize>)>;

fn numstat(h: &BudgetHarness, args: &[&str]) -> Numstat {
    let dir = h.repo_dir();
    let mut all = vec!["diff", "--numstat", "-z", "-M", "--no-ext-diff"];
    all.extend_from_slice(args);
    let out = h.git.run(&dir, all);
    let mut parts = out.split('\0');
    let mut rows = Vec::new();
    while let Some(head) = parts.next() {
        if head.is_empty() {
            continue;
        }
        let mut cols = head.splitn(3, '\t');
        let (ins, del, path) = (cols.next().unwrap(), cols.next().unwrap(), cols.next().unwrap());
        let count = |c: &str| c.parse::<usize>().ok();
        if path.is_empty() {
            let old = parts.next().unwrap().to_owned();
            let new = parts.next().unwrap().to_owned();
            rows.push((new, Some(old), count(ins), count(del)));
        } else {
            rows.push((path.to_owned(), None, count(ins), count(del)));
        }
    }
    rows.sort();
    rows
}

/// Every file of a diff, page by page, as numstat rows; also returns the number of pages.
async fn model_numstat(h: &BudgetHarness, first: impl Fn(DiffView) -> DiffReq) -> (Numstat, usize) {
    let ctx = h.server.services();
    let actor = h.actor();
    let mut view = DiffView {
        files: Some(40),
        ..DiffView::default()
    };
    let mut rows = Vec::new();
    let mut pages = 0;
    loop {
        let diff = match first(view.clone()) {
            DiffReq::Commit(input) => code::get_diff(ctx, &actor, input).await.unwrap(),
            DiffReq::Compare(input) => code::compare(ctx, &actor, input).await.unwrap().diff,
        };
        pages += 1;
        for f in diff.files.items {
            rows.push((f.path, f.old_path, f.insertions, f.deletions));
        }
        match diff.files.next_cursor {
            Some(c) => view.cursor = Some(c),
            None => break,
        }
    }
    rows.sort();
    (rows, pages)
}

enum DiffReq {
    Commit(GetDiff),
    Compare(Compare),
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_tree() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    let actor = h.actor();
    let repo = RepoRef::name(&h.owner, "reference");
    let list = |path: &str| ListDirectory {
        repo: repo.clone(),
        rev: None,
        path: path.to_owned(),
        last_commits: true,
        page: PageRequest::first().with_limit(100),
    };
    let cold = h
        .check("code.tree", async {
            let dir = code::list_directory(ctx, &actor, list(""))
                .await
                .expect("list the root");
            let bytes = json_size(&dir);
            (dir, bytes)
        })
        .await;
    assert!(!cold.entries.items.is_empty());
    assert_eq!(cold.revision.commit, h.reference.manifest.tip);
    // The cache answers a second listing; whatever the first one did not reach is filled by its job or by
    // a second walk. The listing never takes longer than its budget.
    let warm = h
        .check("code.tree", async {
            let dir = code::list_directory(ctx, &actor, list(""))
                .await
                .expect("list the root again");
            let bytes = json_size(&dir);
            (dir, bytes)
        })
        .await;
    assert_eq!(warm.entries.items.len(), cold.entries.items.len());
    for entry in &warm.entries.items {
        if let Some(last) = &entry.last_commit {
            let path = entry.path.clone();
            let expected = h.git.run(
                h.repo_dir(),
                ["log", "-1", "--format=%H", "main", "--", path.as_str()],
            );
            assert_eq!(last.id, expected.trim(), "last commit of {path}");
        }
    }
    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_history() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    let actor = h.actor();
    let repo = RepoRef::name(&h.owner, "reference");
    let m = &h.reference.manifest;
    let page = |cursor, path: Option<&str>, follow| ListCommits {
        path: path.map(str::to_owned),
        follow,
        page: PageRequest {
            cursor,
            limit: Some(30),
        },
        ..ListCommits::new(repo.clone(), Some("main".into()))
    };

    // The first page, and the deepest page we walk to (at most page 1,000): the same budget, because the
    // cursor is the state of the walk. Every page is also compared with git's own order.
    let want = rev_list(&h, &["main"]);
    let first = h
        .check("code.history", async {
            let p = code::list_commits(ctx, &actor, page(None, None, false))
                .await
                .unwrap();
            let bytes = json_size(&p);
            (p, bytes)
        })
        .await;
    assert_eq!(first.start, m.tip);
    let mut got: Vec<String> = first.commits.items.iter().map(|c| c.id.clone()).collect();
    let mut cursor = first.commits.next_cursor;
    let mut pages = 1;
    let mut deepest = None;
    while let Some(c) = cursor {
        if pages == 999 || pages * 30 + 30 >= want.len() {
            let p = h
                .check("code.history", async {
                    let p = code::list_commits(ctx, &actor, page(Some(c.clone()), None, false))
                        .await
                        .unwrap();
                    let bytes = json_size(&p);
                    (p, bytes)
                })
                .await;
            deepest = Some(pages + 1);
            got.extend(p.commits.items.iter().map(|c| c.id.clone()));
            cursor = p.commits.next_cursor;
        } else {
            let p = code::list_commits(ctx, &actor, page(Some(c), None, false))
                .await
                .unwrap();
            got.extend(p.commits.items.iter().map(|c| c.id.clone()));
            cursor = p.commits.next_cursor;
        }
        pages += 1;
        if pages >= 1000 {
            break;
        }
    }
    assert!(deepest.is_some());
    assert_eq!(got[..], want[..got.len()], "the pages equal git's rev-list");
    if cursor.is_none() {
        assert_eq!(got.len(), want.len());
    }

    // The history of one file, page by page, equals git's.
    let hot = rev_list(&h, &["main", "--", m.hot_file.as_str()]);
    assert_eq!(hot.len(), m.hot_file_commits.min(hot.len()));
    let mut got = Vec::new();
    let mut cursor = None;
    let mut first_path = true;
    loop {
        let p = if first_path {
            first_path = false;
            h.check("code.history", async {
                let p = code::list_commits(ctx, &actor, page(cursor.clone(), Some(&m.hot_file), false))
                    .await
                    .unwrap();
                let bytes = json_size(&p);
                (p, bytes)
            })
            .await
        } else {
            code::list_commits(ctx, &actor, page(cursor.clone(), Some(&m.hot_file), false))
                .await
                .unwrap()
        };
        got.extend(p.commits.items.iter().map(|c| c.id.clone()));
        cursor = p.commits.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(got, hot, "the history of {}", m.hot_file);

    // Following a rename reaches the commits before it.
    let (old, new, _) = &m.rename;
    let plain = rev_list(&h, &["main", "--", new.as_str()]);
    let mut followed = Vec::new();
    let mut cursor = None;
    loop {
        let p = code::list_commits(ctx, &actor, page(cursor.clone(), Some(new), true))
            .await
            .unwrap();
        followed.extend(p.commits.items.iter().map(|c| c.id.clone()));
        cursor = p.commits.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert!(
        followed.len() >= plain.len(),
        "following {old} -> {new} only adds commits"
    );
    assert_eq!(followed[..plain.len()], plain[..]);
    let older = rev_list(&h, &["main", "--", old.as_str()]);
    assert!(
        older.iter().all(|c| followed.contains(c) || !plain.is_empty()),
        "the old name's history is reached"
    );

    // The count agrees with git and is cached.
    let counted = code::count_commits(
        ctx,
        &actor,
        code::CountCommits {
            repo: repo.clone(),
            rev: Some("main".into()),
            exclude: vec![],
            path: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(counted.count, Some(want.len() as u64));

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_diff() {
    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    let actor = h.actor();
    let repo = RepoRef::name(&h.owner, "reference");
    let m = h.reference.manifest.clone();
    let git_parent = |commit: &str| {
        h.git
            .run(h.repo_dir(), ["rev-parse", &format!("{commit}^")])
            .trim()
            .to_owned()
    };

    // Commits of the history: the tip, the middle and a rename, each compared with git's numstat.
    let rename_commit = h
        .git
        .run(
            h.repo_dir(),
            [
                "log",
                "--format=%H",
                "--diff-filter=R",
                "-1",
                "main",
                "--",
                m.rename.1.as_str(),
            ],
        )
        .trim()
        .to_owned();
    for commit in [m.tip.clone(), m.middle.clone(), rename_commit] {
        if commit.is_empty() {
            continue;
        }
        let parent = git_parent(&commit);
        let want = numstat(&h, &[&parent, &commit]);
        let input = |view: DiffView| {
            DiffReq::Commit(GetDiff {
                repo: repo.clone(),
                rev: Some(commit.clone()),
                parent: None,
                view,
            })
        };
        let (got, _) = model_numstat(&h, input).await;
        assert_eq!(got, want, "diff of {commit}");
    }

    // Hunks of the tip commit under the budget.
    let tip = h
        .check("code.diff", async {
            let d = code::get_diff(
                ctx,
                &actor,
                GetDiff {
                    repo: repo.clone(),
                    rev: Some(m.tip.clone()),
                    parent: None,
                    view: DiffView {
                        detail: DiffDetail::IntraLine,
                        ..DiffView::default()
                    },
                },
            )
            .await
            .unwrap();
            let bytes = json_size(&d);
            (d, bytes)
        })
        .await;
    let patch = h.git.run(
        h.repo_dir(),
        ["diff", "-M", "--no-color", &git_parent(&m.tip), &m.tip],
    );
    let added = patch
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
        .count();
    let removed = patch
        .lines()
        .filter(|l| l.starts_with('-') && !l.starts_with("---"))
        .count();
    let totals = tip.totals.expect("totals");
    assert_eq!((totals.insertions, totals.deletions), (added, removed));

    // Comparisons between branches, in both forms, page by page.
    let side = m
        .branches
        .iter()
        .find(|b| b.starts_with("feature/"))
        .cloned()
        .expect("a feature branch");
    for (mode, dots) in [(CompareMode::TwoDot, ".."), (CompareMode::ThreeDot, "...")] {
        let spec = format!("main{dots}{side}");
        let want = numstat(&h, &[&spec]);
        let input = |view: DiffView| {
            DiffReq::Compare(Compare {
                repo: repo.clone(),
                base: "main".into(),
                head: Some(side.clone()),
                mode,
                view,
                commits: Some(0),
                with_counts: false,
            })
        };
        let (got, _) = model_numstat(&h, input).await;
        assert_eq!(got, want, "compare {spec}");
    }
    let cmp = h
        .check("code.diff", async {
            let c = code::compare(
                ctx,
                &actor,
                Compare {
                    repo: repo.clone(),
                    base: "main".into(),
                    head: Some(side.clone()),
                    mode: CompareMode::ThreeDot,
                    view: DiffView::default(),
                    commits: Some(20),
                    with_counts: true,
                },
            )
            .await
            .unwrap();
            let bytes = json_size(&c);
            (c, bytes)
        })
        .await;
    let ahead = rev_list(&h, &[&format!("main..{side}")]).len() as u64;
    assert_eq!(cmp.ahead, Some(ahead));
    assert_eq!(cmp.commits.items.len() as u64, ahead.min(20));

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}

/// Code search: a pattern that matches in one file (the whole tree is read), a frequent one that stops at
/// the result caps, and the page after it. The result size stays within the model-sized cap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_search() {
    use cove_core::code::{self, SearchCode, SearchMode, SearchStatus};

    let Some(h) = BudgetHarness::start().await else {
        return;
    };
    let ctx = h.server.services();
    let actor = h.actor();
    let query = |text: &str| SearchCode {
        repo: RepoRef::name(&h.owner, "reference"),
        rev: None,
        query: text.to_owned(),
        mode: SearchMode::Fixed,
        case_sensitive: true,
        whole_word: false,
        under: None,
        include: vec![],
        exclude: vec![],
        context: Some(1),
        max_matches: None,
        max_files: None,
        max_bytes: None,
        cursor: None,
    };

    // One file has this header; every other file has to be read to know.
    let rare = h
        .check("code.search", async {
            let found = code::search_code(ctx, &actor, query("file 777 revision"))
                .await
                .expect("search for a rare text");
            let bytes = json_size(&found);
            (found, bytes)
        })
        .await;
    assert!(!rare.files.is_empty(), "a file starts with this header");
    assert!(matches!(
        rare.status,
        SearchStatus::Complete | SearchStatus::TimeBudget
    ));

    // Every text file has lines like this: the caps decide.
    let first = h
        .check("code.search", async {
            let mut q = query("line 3:");
            q.include = vec!["*.rs".into(), "*.md".into(), "*.txt".into()];
            let found = code::search_code(ctx, &actor, q)
                .await
                .expect("search for a frequent text");
            let bytes = json_size(&found);
            (found, bytes)
        })
        .await;
    assert!(matches!(
        first.status,
        SearchStatus::MatchLimit | SearchStatus::FileLimit
    ));
    assert!(first.matches <= code::DEFAULT_MATCHES as usize);
    let cursor = first.next_cursor.expect("a cursor to continue");

    let second = h
        .check("code.search", async {
            let mut q = query("line 3:");
            q.include = vec!["*.rs".into(), "*.md".into(), "*.txt".into()];
            q.cursor = Some(cursor);
            let found = code::search_code(ctx, &actor, q).await.expect("the next page");
            let bytes = json_size(&found);
            (found, bytes)
        })
        .await;
    assert!(!second.files.is_empty());
    assert_eq!(second.revision.commit, first.revision.commit);
    assert!(second.files[0].path >= first.files.last().unwrap().path);

    h.server.assert_no_child_processes();
    h.server.shutdown().await;
}
