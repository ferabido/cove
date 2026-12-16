//! Shared setup of the differential tests of the write operations: a source repository built by the git
//! program, its bare copy under the storage of the forge, and a way to make the same change with git.

#![allow(dead_code)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cove_git::write::Identity;
use cove_git::{GitExecutor, RepoStorage, repo_path};
use cove_test::GitClient;

pub const LONG: Duration = Duration::from_secs(60);
pub const T: i64 = 1_767_225_600;

pub struct World {
    pub git: GitClient,
    pub storage: RepoStorage,
    pub bare: PathBuf,
    pub root: PathBuf,
    pub format: &'static str,
}

/// Repository 1 with `files` (path, content, executable) committed on `main` at time `T`, made by git.
pub fn world(format: &'static str, files: &[(&str, &str, bool)]) -> Option<World> {
    let git = GitClient::find()?;
    let root = git
        .env()
        .root()
        .join(format!("write-{format}-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let storage = RepoStorage::new(GitExecutor::default(), root.join("repos"), root.join("trash"));
    let source = root.join("source");
    git.command(&root)
        .args(["init", "-q", "-b", "main", &format!("--object-format={format}")])
        .args([&source])
        .run();
    write_files(&source, files);
    git.run(&source, ["add", "-A"]);
    commit_as(&git, &source, "initial", &who(T));
    let bare = repo_path(storage.repos_dir(), 1);
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    git.command(&root)
        .args(["clone", "-q", "--bare"])
        .args([&source, &bare])
        .run();
    Some(World {
        git,
        storage,
        bare,
        root,
        format,
    })
}

pub fn who(seconds: i64) -> Identity {
    Identity {
        name: "Ada Lovelace".into(),
        email: "ada@example.org".into(),
        seconds,
        offset_minutes: 0,
    }
}

pub fn write_files(dir: &Path, files: &[(&str, &str, bool)]) {
    for (path, content, executable) in files {
        let target = dir.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, content).unwrap();
        if *executable {
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// `git commit -m message` with the identity and time of `who`.
pub fn commit_as(git: &GitClient, dir: &Path, message: &str, who: &Identity) {
    let date = format!("{} +0000", who.seconds);
    git.command(dir)
        .args(["commit", "-q", "--allow-empty", "-m", message])
        .env("GIT_AUTHOR_NAME", &who.name)
        .env("GIT_AUTHOR_EMAIL", &who.email)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", &who.name)
        .env("GIT_COMMITTER_EMAIL", &who.email)
        .env("GIT_COMMITTER_DATE", &date)
        .run();
}

impl World {
    /// A clone of the bare repository (as it is now) to make the expected change in.
    pub fn clone_for_git(&self, name: &str) -> PathBuf {
        let dir = self.root.join(name);
        self.git
            .command(&self.root)
            .args(["clone", "-q", "-b", "main"])
            .args([&self.bare, &dir])
            .run();
        dir
    }

    pub fn rev(&self, dir: &Path, rev: &str) -> String {
        self.git.run(dir, ["rev-parse", rev]).trim().to_owned()
    }

    /// `git ls-tree -r` of a revision of the bare repository.
    pub fn listing(&self, rev: &str) -> String {
        self.git.run(&self.bare, ["ls-tree", "-r", rev])
    }

    pub fn fsck(&self) {
        self.git.run(&self.bare, ["fsck", "--strict"]);
    }
}
