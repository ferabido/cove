//! Service budgets (E24.3, docs/dev/budgets.md) for what exists today: repository services and the git
//! transports, on the reference repository of the selected profile (`COVE_BUDGET_PROFILE`: `ci` = medium,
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
