//! Packing after pushes (E24.9): loose objects above the limit go into a pack, many packs are combined, and
//! nothing is lost on the way.

use std::time::Duration;

use cove_git::{AutoPackLimits, GitExecutor, RepoStorage, repo_path};
use cove_test::{GitClient, RepoFixture};

const LONG: Duration = Duration::from_secs(60);

/// A new commit with a new file, pushed from `work` with git (a small push stays loose).
fn push_commit(git: &GitClient, work: &std::path::Path, n: i64) -> String {
    std::fs::write(work.join(format!("f{n}")), format!("line {n}\n")).unwrap();
    git.run(work, ["add", "-A"]);
    git.run(work, ["commit", "-q", "-m", "more"]);
    git.run(work, ["push", "-q", "origin", &format!("HEAD:refs/heads/b{n}")]);
    git.run(work, ["rev-parse", "HEAD"]).trim().to_owned()
}

#[tokio::test]
async fn loose_objects_are_packed_and_packs_are_combined() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let data = git.env().root().join("data");
    let storage = RepoStorage::new(GitExecutor::default(), data.join("repos"), data.join("trash"));
    let fixture = RepoFixture::new()
        .commit("Initial commit", &[("README.md", "# Demo\n")])
        .commit("Add code", &[("src/main.rs", "fn main() {}\n")])
        .build_bare(&git, repo_path(storage.repos_dir(), 12));
    let count = |key: &str| -> u64 {
        git.run(fixture.path(), ["count-objects", "-v"])
            .lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.trim().parse().ok()))
            .unwrap()
    };
    let work = data.join("work");
    git.run(
        &data,
        [
            "clone",
            "-q",
            fixture.path().to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    let tip = push_commit(&git, &work, 100);
    assert!(count("count:") >= 3, "the commits are loose");

    // Below the limit nothing happens.
    let idle = storage
        .auto_pack(
            12,
            AutoPackLimits {
                loose: 1000,
                packs: 20,
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(!idle.packed && idle.loose_after == idle.loose_before, "{idle:?}");

    // Above it the loose objects go into a pack and the loose copies go.
    let limits = AutoPackLimits { loose: 1, packs: 2 };
    let first = storage.auto_pack(12, limits, LONG).await.unwrap();
    assert!(first.packed && !first.consolidated, "{first:?}");
    assert_eq!((count("count:"), count("packs:")), (0, 1), "{first:?}");

    // More pushes make more packs; above the pack limit all are combined into one.
    let mut parent = tip;
    for n in 101..103 {
        parent = push_commit(&git, &work, n);
        let report = storage.auto_pack(12, limits, LONG).await.unwrap();
        assert!(report.packed, "{report:?}");
    }
    assert_eq!(count("packs:"), 3);
    let combined = storage.auto_pack(12, limits, LONG).await.unwrap();
    assert!(combined.consolidated, "{combined:?}");
    assert_eq!((count("count:"), count("packs:")), (0, 1), "{combined:?}");

    // Everything is still there.
    git.run(fixture.path(), ["fsck", "--strict"]);
    assert_eq!(
        git.run(fixture.path(), ["rev-parse", "refs/heads/b102"]).trim(),
        parent
    );
}
