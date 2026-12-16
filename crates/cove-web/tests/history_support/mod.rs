//! Shared fixture of the history page tests (commit list, branches and tags, blame): alice's public
//! repository `hist` with a rename, two authors and branches, built with the git client and mirrored into the
//! server's repository directory.

#![allow(dead_code, reason = "each test file uses some of the helpers")]

use std::path::{Path, PathBuf};

use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_core::{Actor, Ctx};
use cove_test::clients::{FIXED_TIME, git_date};
use cove_test::{GitClient, TestClient, TestServer};

pub const PASSWORD: &str = "a long setup passphrase";

pub struct World {
    pub server: TestServer,
    pub git: GitClient,
    pub work: PathBuf,
    /// The id of the repository `alice/hist`.
    pub repo: cove_core::RepoId,
    /// `main` commits, oldest first.
    pub main: Vec<String>,
}

pub async fn create_user(ctx: &Ctx, name: &str, email: &str) {
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: email.into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

pub async fn sign_in(client: &TestClient, login: &str) {
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", login), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
}

/// One commit of the work tree as `name <email>` at `time` (seconds after the epoch).
pub fn commit(git: &GitClient, work: &Path, message: &str, who: (&str, &str), time: i64) -> String {
    let date = git_date(time);
    git.command(work)
        .args(["commit", "-q", "--allow-empty", "-m", message])
        .env("GIT_AUTHOR_NAME", who.0)
        .env("GIT_AUTHOR_EMAIL", who.1)
        .env("GIT_COMMITTER_NAME", who.0)
        .env("GIT_COMMITTER_EMAIL", who.1)
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_DATE", &date)
        .run();
    git.run(work, ["rev-parse", "HEAD"]).trim().to_owned()
}

pub fn write(work: &Path, path: &str, text: &str) {
    let file = work.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

const ALICE: (&str, &str) = ("Alice A", "alice@example.org");
const DEV: (&str, &str) = ("Dev Else", "dev@elsewhere.example");

/// `alice/hist`:
///
/// - `main`: "add notes" (alice, `notes.txt`), "second line" (dev), "rename notes" (alice, `docs/notes.txt`),
///   "add four" (alice, also `README.md`), "main moves on" (now, alice, `main.txt`)
/// - `feature/x`: from "add four", one commit "feature work" (dev, now, `feature.txt`)
/// - `old/stale`: from "add notes", one old commit
/// - tags `v1` (lightweight, "add notes"), `v2` (annotated, "add four", message "Release two")
pub async fn world() -> Option<World> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    let ctx = server.services();
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    create_user(ctx, "alice", ALICE.1).await;
    create_user(ctx, "bob", "bob@example.com").await;
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: "hist".to_owned(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let work = git.env().work_dir().join("hist-fixture");
    git.run(
        git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    let t = FIXED_TIME;
    let mut main = Vec::new();
    write(&work, "notes.txt", "one\ntwo\nthree\n");
    git.run(&work, ["add", "-A"]);
    main.push(commit(&git, &work, "add notes", ALICE, t));
    git.run(&work, ["tag", "v1"]);
    git.run(&work, ["branch", "old/stale"]);
    write(&work, "notes.txt", "one\nTWO\nthree\n");
    git.run(&work, ["add", "-A"]);
    main.push(commit(&git, &work, "second line", DEV, t + 60));
    std::fs::create_dir_all(work.join("docs")).unwrap();
    git.run(&work, ["mv", "notes.txt", "docs/notes.txt"]);
    main.push(commit(&git, &work, "rename notes", ALICE, t + 120));
    write(&work, "docs/notes.txt", "one\nTWO\nthree\nfour\n");
    write(&work, "README.md", "# Hist\n");
    git.run(&work, ["add", "-A"]);
    main.push(commit(&git, &work, "add four", ALICE, t + 180));
    git.command(&work)
        .args(["tag", "-a", "v2", "-m", "Release two"])
        .env("GIT_COMMITTER_DATE", git_date(t + 200))
        .run();
    // The old branch: one commit far in the past.
    git.run(&work, ["checkout", "-q", "old/stale"]);
    write(&work, "old.txt", "old\n");
    git.run(&work, ["add", "-A"]);
    commit(&git, &work, "old work", ALICE, t + 10);
    git.run(&work, ["checkout", "-q", "main"]);
    // An active branch (now) that is ahead by one and behind by one.
    git.run(&work, ["checkout", "-q", "-b", "feature/x"]);
    write(&work, "feature.txt", "feature\n");
    git.run(&work, ["add", "-A"]);
    commit(&git, &work, "feature work", DEV, now());
    git.run(&work, ["checkout", "-q", "main"]);
    write(&work, "main.txt", "main\n");
    git.run(&work, ["add", "-A"]);
    main.push(commit(&git, &work, "main moves on", ALICE, now()));
    git.run(
        &work,
        [
            "push",
            "-q",
            "--mirror",
            server.repo_dir(repo.id).to_str().unwrap(),
        ],
    );
    Some(World {
        repo: repo.id,
        server,
        git,
        work,
        main,
    })
}

/// A second repository `alice/<name>`: `build` fills a fresh work tree (it commits itself), then everything
/// is mirrored into the server's repository directory.
pub async fn add_repo(w: &World, name: &str, build: impl FnOnce(&GitClient, &Path)) -> cove_core::RepoId {
    let repo = repos::create_repository(
        w.server.services(),
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".to_owned())),
            name: name.to_owned(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let work = w.git.env().work_dir().join(format!("{name}-fixture"));
    w.git.run(
        w.git.env().work_dir(),
        ["init", "-q", "-b", "main", work.to_str().unwrap()],
    );
    build(&w.git, &work);
    w.git.run(
        &work,
        [
            "push",
            "-q",
            "--mirror",
            w.server.repo_dir(repo.id).to_str().unwrap(),
        ],
    );
    repo.id
}

/// `(line number, commit)` pairs of `git blame --porcelain` for `path` at `rev`.
pub fn git_blame(git: &GitClient, work: &Path, rev: &str, path: &str) -> Vec<(usize, String)> {
    let out = git.run(work, ["blame", "--porcelain", rev, "--", path]);
    let mut lines = Vec::new();
    for line in out.lines() {
        let mut parts = line.split(' ');
        let (Some(sha), Some(_orig), Some(fin)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if sha.len() == 40
            && sha.bytes().all(|b| b.is_ascii_hexdigit())
            && !line.starts_with('\t')
            && let Ok(n) = fin.parse::<usize>()
        {
            lines.push((n, sha.to_owned()));
        }
    }
    lines.sort();
    lines.dedup();
    lines
}
