//! The typed repository operations on a repository made by the git program (E05.1): the facts and the
//! default branch of a bare repository with history, as a push would leave it.

use std::time::Duration;

use cove_git::{GitError, GitExecutor, ObjectFormat, RepoStorage, repo_path};
use cove_test::{GitClient, RepoFixture};

const LONG: Duration = Duration::from_secs(60);

#[tokio::test]
async fn facts_and_default_branch_of_a_repository_made_by_git() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let data = git.env().root().join("data");
    let storage = RepoStorage::new(GitExecutor::default(), data.join("repos"), data.join("trash"));
    let fixture = RepoFixture::new()
        .commit("Initial commit", &[("README.md", "# Demo\n")])
        .branch("dev")
        .commit("Add code", &[("src/main.rs", "fn main() {}\n")])
        .checkout("main")
        .build_bare(&git, repo_path(storage.repos_dir(), 12));

    let facts = storage.facts(12, LONG).await.unwrap();
    assert!(!facts.empty);
    assert_eq!(facts.head_branch.as_deref(), Some("main"));
    assert_eq!(facts.object_format, ObjectFormat::Sha1);
    assert!(facts.size_bytes > 0, "{facts:?}");

    storage.set_default_branch(12, "dev", LONG).await.unwrap();
    assert_eq!(
        storage.facts(12, LONG).await.unwrap().head_branch.as_deref(),
        Some("dev")
    );
    // git sees the same HEAD.
    let head = git.run(fixture.path(), ["symbolic-ref", "HEAD"]);
    assert_eq!(head.trim(), "refs/heads/dev");

    let missing = storage
        .set_default_branch(12, "no-such-branch", LONG)
        .await
        .unwrap_err();
    assert!(matches!(missing, GitError::NoSuchBranch), "{missing}");
}
