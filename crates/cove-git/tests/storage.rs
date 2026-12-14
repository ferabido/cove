//! The typed repository operations on a repository made by the git program (E05.1): the facts and the
//! default branch of a bare repository with history, as a push would leave it.

use std::time::Duration;

use cove_git::{GitError, GitExecutor, ObjectFormat, ReadFiles, RepoStorage, repo_path};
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

#[tokio::test]
async fn files_are_read_from_the_default_branch() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let data = git.env().root().join("data-read");
    let storage = RepoStorage::new(GitExecutor::default(), data.join("repos"), data.join("trash"));
    RepoFixture::new()
        .commit(
            "Initial commit",
            &[
                ("README.md", "# Demo\n"),
                (".github/ISSUE_TEMPLATE/bug.md", "bug\n"),
                (".github/ISSUE_TEMPLATE/a.yml", "a\n"),
                (".github/ISSUE_TEMPLATE/big.md", &"x".repeat(100)),
                (".github/ISSUE_TEMPLATE/sub/deep.md", "deep\n"),
                (".github/PULL_REQUEST_TEMPLATE.md", "pr\n"),
            ],
        )
        .branch("dev")
        .commit("On dev", &[("PULL_REQUEST_TEMPLATE.md", "dev only\n")])
        .checkout("main")
        .build_bare(&git, repo_path(storage.repos_dir(), 5));
    let what = ReadFiles {
        files: vec![
            "PULL_REQUEST_TEMPLATE.md".into(),
            ".github/PULL_REQUEST_TEMPLATE.md".into(),
            "README.md/not-a-dir".into(),
        ],
        dirs: vec![".github/ISSUE_TEMPLATE".into(), "docs".into(), "README.md".into()],
        max_file_bytes: 50,
        max_dir_entries: 10,
    };
    let read = storage
        .read_default_branch_files(5, what.clone(), LONG)
        .await
        .unwrap();
    assert_eq!(read.branch.as_deref(), Some("main"));
    let paths: Vec<&str> = read.files.iter().map(|f| f.path.as_str()).collect();
    // Single files first, then the directory in name order; the big file, the subdirectory, the missing
    // and the non-directory paths are skipped; the file of the other branch is not read.
    assert_eq!(
        paths,
        [
            ".github/PULL_REQUEST_TEMPLATE.md",
            ".github/ISSUE_TEMPLATE/a.yml",
            ".github/ISSUE_TEMPLATE/bug.md"
        ]
    );
    assert_eq!(read.files[2].data, b"bug\n");

    // The default branch decides.
    storage.set_default_branch(5, "dev", LONG).await.unwrap();
    let read = storage.read_default_branch_files(5, what, LONG).await.unwrap();
    assert_eq!(read.files[0].path, "PULL_REQUEST_TEMPLATE.md");

    // A repository without commits has no files; a missing one is not found.
    let empty = RepoFixture::new().build_bare(&git, repo_path(storage.repos_dir(), 6));
    drop(empty);
    let none = storage
        .read_default_branch_files(6, ReadFiles::default(), LONG)
        .await
        .unwrap();
    assert!(none.files.is_empty());
    let missing = storage
        .read_default_branch_files(7, ReadFiles::default(), LONG)
        .await
        .unwrap_err();
    assert!(matches!(missing, GitError::NotFound), "{missing}");
}
