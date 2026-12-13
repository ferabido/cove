//! Fixtures: repositories with history, built through the isolated git client.
//!
//! ```no_run
//! # use cove_test::{GitClient, RepoFixture};
//! let Some(git) = GitClient::find() else { return };
//! let repo = RepoFixture::new()
//!     .commit("Initial commit", &[("README.md", "# Demo\n")])
//!     .tag("v1")
//!     .branch("dev")
//!     .commit("Add code", &[("src/main.rs", "fn main() {}\n")])
//!     .build_bare(&git, git.env().root().join("demo.git"));
//! let dev = repo.rev_parse("dev");
//! ```
//!
//! Commit dates start at [`FIXED_TIME`](crate::clients::FIXED_TIME) and advance by one minute per commit,
//! so the same fixture always has the same object ids.
//!
//! Users: the user model arrives with the services in M02 (`cove-core`). A user fixture will create users
//! (and their tokens) through those services; until then there is none, and tests do not fake users in
//! the database.

use std::path::{Component, Path, PathBuf};

use crate::clients::{FIXED_TIME, GitClient, git_date};

/// One step of a fixture.
#[derive(Clone, Debug)]
enum Step {
    Commit {
        message: String,
        files: Vec<(String, String)>,
    },
    Branch(String),
    Checkout(String),
    Tag(String),
    AnnotatedTag {
        name: String,
        message: String,
    },
}

/// A description of a repository with history. Build it with [`build`](Self::build) (with a work tree)
/// or [`build_bare`](Self::build_bare).
#[derive(Clone, Debug)]
pub struct RepoFixture {
    default_branch: String,
    steps: Vec<Step>,
}

impl Default for RepoFixture {
    fn default() -> Self {
        Self::new()
    }
}

impl RepoFixture {
    /// An empty repository whose first branch is `main`.
    pub fn new() -> RepoFixture {
        RepoFixture {
            default_branch: "main".to_owned(),
            steps: Vec::new(),
        }
    }

    /// Names the first branch (and the `HEAD` of a bare build) instead of `main`.
    pub fn default_branch(mut self, name: &str) -> Self {
        name.clone_into(&mut self.default_branch);
        self
    }

    /// Writes `files` (relative paths, `/` creates directories) on the current branch and commits all
    /// changes with `message`. An empty list makes an empty commit.
    pub fn commit(mut self, message: &str, files: &[(&str, &str)]) -> Self {
        let files = files
            .iter()
            .map(|(path, content)| {
                check_relative(path);
                ((*path).to_owned(), (*content).to_owned())
            })
            .collect();
        self.steps.push(Step::Commit {
            message: message.to_owned(),
            files,
        });
        self
    }

    /// Creates the branch `name` at the current commit and switches to it.
    pub fn branch(mut self, name: &str) -> Self {
        self.steps.push(Step::Branch(name.to_owned()));
        self
    }

    /// Switches to the existing branch `name`.
    pub fn checkout(mut self, name: &str) -> Self {
        self.steps.push(Step::Checkout(name.to_owned()));
        self
    }

    /// Creates the lightweight tag `name` at the current commit.
    pub fn tag(mut self, name: &str) -> Self {
        self.steps.push(Step::Tag(name.to_owned()));
        self
    }

    /// Creates the annotated tag `name` with `message` at the current commit.
    pub fn annotated_tag(mut self, name: &str, message: &str) -> Self {
        self.steps.push(Step::AnnotatedTag {
            name: name.to_owned(),
            message: message.to_owned(),
        });
        self
    }

    /// Builds the repository with a work tree at `path` (which must not exist or be empty). `HEAD` is
    /// left on the branch of the last step.
    #[track_caller]
    pub fn build(&self, git: &GitClient, path: impl AsRef<Path>) -> FixtureRepo {
        let path = absolute(path.as_ref());
        git.command(git.env().work_dir())
            .args(["init", "-q", "-b", self.default_branch.as_str()])
            .args([&path])
            .run();
        let mut commits = 0i64;
        for step in &self.steps {
            match step {
                Step::Commit { message, files } => {
                    for (file, content) in files {
                        let target = path.join(file);
                        if let Some(parent) = target.parent() {
                            std::fs::create_dir_all(parent).expect("create fixture directories");
                        }
                        std::fs::write(&target, content).expect("write a fixture file");
                    }
                    git.run(&path, ["add", "-A"]);
                    let date = git_date(FIXED_TIME + commits * 60);
                    git.command(&path)
                        .args(["commit", "-q", "--allow-empty", "-m", message.as_str()])
                        .env("GIT_AUTHOR_DATE", &date)
                        .env("GIT_COMMITTER_DATE", &date)
                        .run();
                    commits += 1;
                }
                Step::Branch(name) => {
                    git.run(&path, ["checkout", "-q", "-b", name.as_str()]);
                }
                Step::Checkout(name) => {
                    git.run(&path, ["checkout", "-q", name.as_str()]);
                }
                Step::Tag(name) => {
                    git.run(&path, ["tag", name.as_str()]);
                }
                Step::AnnotatedTag { name, message } => {
                    // The tagger date follows the last commit, so it is fixed as well.
                    let date = git_date(FIXED_TIME + commits * 60 - 30);
                    git.command(&path)
                        .args(["tag", "-a", name.as_str(), "-m", message.as_str()])
                        .env("GIT_COMMITTER_DATE", &date)
                        .run();
                }
            }
        }
        FixtureRepo {
            path,
            git: git.clone(),
        }
    }

    /// Builds the repository as a bare repository at `path` (which must not exist or be empty), with
    /// every branch and tag and `HEAD` on the default branch. Uses a work tree in the client's temporary
    /// directory, which is removed afterwards.
    #[track_caller]
    pub fn build_bare(&self, git: &GitClient, path: impl AsRef<Path>) -> FixtureRepo {
        let path = absolute(path.as_ref());
        let work = tempfile::Builder::new()
            .prefix("fixture-")
            .tempdir_in(git.env().work_dir())
            .expect("create the work tree of a fixture");
        let source = self.build(git, work.path().join("repo"));
        git.command(git.env().work_dir())
            .args(["init", "-q", "--bare", "-b", self.default_branch.as_str()])
            .args([&path])
            .run();
        if !self.steps.is_empty() {
            git.command(source.path())
                .args(["push", "-q", "--mirror"])
                .args([&path])
                .run();
        }
        FixtureRepo {
            path,
            git: git.clone(),
        }
    }
}

/// A built fixture repository.
#[derive(Clone, Debug)]
pub struct FixtureRepo {
    path: PathBuf,
    git: GitClient,
}

impl FixtureRepo {
    /// Where it is (the work tree, or the bare repository).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The git client it was built with.
    pub fn git(&self) -> &GitClient {
        &self.git
    }

    /// The object id `rev` names (`git rev-parse --verify`), for example `main`, `v1^{commit}` or
    /// `dev~1`.
    #[track_caller]
    pub fn rev_parse(&self, rev: &str) -> String {
        self.git
            .run(&self.path, ["rev-parse", "--verify", "-q", rev])
            .trim()
            .to_owned()
    }

    /// Every reference with its object id (`git for-each-ref`), sorted by name.
    #[track_caller]
    pub fn refs(&self) -> Vec<(String, String)> {
        self.git
            .run(&self.path, ["for-each-ref", "--format=%(refname) %(objectname)"])
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(name, id)| (name.to_owned(), id.to_owned()))
            .collect()
    }
}

/// Relative and inside the work tree: no root, no `..`, not into `.git`.
#[track_caller]
fn check_relative(path: &str) {
    let p = Path::new(path);
    let ok = !path.is_empty()
        && p.components().all(|c| matches!(c, Component::Normal(_)))
        && p.components().next() != Some(Component::Normal(".git".as_ref()));
    assert!(
        ok,
        "fixture file paths must be relative and stay in the work tree: {path:?}"
    );
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir().expect("the current directory").join(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_paths_must_stay_in_the_work_tree() {
        check_relative("README.md");
        check_relative("src/lib.rs");
        for bad in ["", "/etc/passwd", "../x", "a/../../x", ".git/config", "./x"] {
            let result = std::panic::catch_unwind(|| check_relative(bad));
            assert!(result.is_err(), "{bad:?} was accepted");
        }
    }
}
