//! Language statistics (E07.19): the job's computation on a fixture repository with vendored, generated
//! and documentation files, attributes and a moving default branch; the statistics in the repository
//! summary; the job handler's failures.

use cove_git::code::TestEdit;
use cove_git::{GitRepo, repo_path};

use super::repos::{Fixture, user};
use crate::languages::{self, Computed};
use crate::repos::{self, RepoRef, Visibility};

const T: i64 = 1_767_225_600;

#[tokio::test]
async fn statistics_follow_the_default_branch_with_linguist_attributes() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let ctx = f.ctx();
    let alice = user(f.alice, false);

    // Nothing pushed yet: nothing to count.
    assert_eq!(languages::compute(ctx, repo.id).await.unwrap(), Computed::Cleared);
    let before = repos::get_repository(ctx, &alice, repo.id.into()).await.unwrap();
    assert_eq!(before.languages, None);

    let main_rs = "fn main() {}\n// more\n";
    let example_py = "print(1)\n";
    let table_inc = "int x;\n";
    let own_go = "package own\n";
    let app_js = "let a = 1;\n";
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    git.test_commit(
        "main",
        &[
            TestEdit::file(
                ".gitattributes",
                "third_party/** linguist-vendored\n*.gen.rs linguist-generated\ndocs/** -linguist-documentation\n\
                 vendor/mine/** linguist-vendored=false\n*.inc linguist-language=C\n",
            ),
            TestEdit::file("src/main.rs", main_rs),
            TestEdit::file("src/api.gen.rs", "x".repeat(5000)),
            TestEdit::file("third_party/big.c", "y".repeat(9000)),
            TestEdit::file("vendor/dep/lib.go", "z".repeat(7000)),
            TestEdit::file("vendor/mine/own.go", own_go),
            TestEdit::file("docs/example.py", example_py),
            TestEdit::file("docs/readme.md", "# docs\n"),
            TestEdit::file("table.inc", table_inc),
            TestEdit::file("web/app.min.js", "w".repeat(4000)),
            TestEdit::file("web/app.js", app_js),
            TestEdit::file("config.json", "{}\n"),
            TestEdit::Symlink("link.rs".into(), "src/main.rs".into()),
        ],
        "everything",
        T,
    )
    .unwrap();

    assert_eq!(languages::compute(ctx, repo.id).await.unwrap(), Computed::Stored);
    let stats = repos::get_repository(ctx, &alice, repo.id.into())
        .await
        .unwrap()
        .languages
        .expect("computed");
    assert_eq!(stats.branch, "main");
    assert_eq!(stats.commit.len(), 40);
    assert!(!stats.truncated);
    // Not counted: the generated, vendored (by attribute and by default), minified and link files, the
    // Markdown and JSON files. Counted against the defaults: the Python file in docs (the attribute switches
    // the default off) and the Go file in vendor/mine.
    let mut expected = vec![
        ("Rust", main_rs.len()),
        ("Python", example_py.len()),
        ("C", table_inc.len()),
        ("Go", own_go.len()),
        ("JavaScript", app_js.len()),
    ];
    expected.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let found: Vec<_> = stats
        .languages
        .iter()
        .map(|l| (l.name.as_str(), usize::try_from(l.bytes).unwrap(), l.files))
        .collect();
    let expected: Vec<_> = expected.into_iter().map(|(n, b)| (n, b, 1)).collect();
    assert_eq!(found, expected);
    assert_eq!(stats.languages[0].color.len(), 6);
    let total = stats.total_bytes();
    assert_eq!(
        usize::try_from(total).unwrap(),
        expected.iter().map(|e| e.1).sum::<usize>()
    );
    assert!(
        (stats.percent(stats.languages[0].bytes) - (stats.languages[0].bytes as f64 * 100.0 / total as f64))
            .abs()
            < 0.06
    );

    // The same tip is not computed again; a new commit is.
    assert_eq!(languages::compute(ctx, repo.id).await.unwrap(), Computed::Current);
    git.test_commit(
        "main",
        &[TestEdit::file("src/big.zig", "q".repeat(500))],
        "zig",
        T + 10,
    )
    .unwrap();
    assert_eq!(languages::compute(ctx, repo.id).await.unwrap(), Computed::Stored);
    let after = repos::get_repository(ctx, &alice, repo.id.into()).await.unwrap();
    let after = after.languages.unwrap();
    assert_ne!(after.commit, stats.commit);
    assert_eq!(after.languages[0].name, "Zig");
    // A branch other than the default one does not matter.
    git.test_commit("feature", &[TestEdit::file("a.rb", "puts 1\n")], "side", T + 20)
        .unwrap();
    assert_eq!(languages::compute(ctx, repo.id).await.unwrap(), Computed::Current);
}

#[tokio::test]
async fn the_job_handler_reports_what_can_be_retried() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    // A payload that does not parse is permanent; a repository that is gone is success.
    let bad = languages::run_job(ctx, "{").await.unwrap_err();
    assert!(!bad.retryable);
    languages::run_job(ctx, "{\"repo\": 99999}").await.unwrap();
    let repo = f.create(f.alice, "demo", Visibility::Private).await;
    languages::run_job(ctx, &format!("{{\"repo\": {}}}", repo.id.get()))
        .await
        .unwrap();
    // Queueing twice leaves one job.
    languages::queue(ctx, repo.id).await.unwrap();
    languages::queue(ctx, repo.id).await.unwrap();
    let queued = crate::jobs::list_jobs(
        ctx,
        &crate::Actor::System,
        crate::jobs::JobQuery {
            name: Some(languages::JOB.to_owned()),
            ..Default::default()
        },
        crate::PageRequest::first(),
    )
    .await
    .unwrap()
    .items;
    assert_eq!(queued.len(), 1);
    // The statistics are part of what the access rules show: a private repository stays hidden.
    let bob = user(f.bob, false);
    assert_eq!(
        languages::get_languages(ctx, &bob, RepoRef::Id(repo.id))
            .await
            .unwrap_err(),
        crate::Error::NotFound
    );
}
