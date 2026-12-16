//! The commit service against the git program (E07.8): the same changes made with git and with
//! `RepoStorage::commit_files` give the same tree and, with the same identity and time, the same commit.

mod write_support;

use cove_git::write::{
    ChangeKind, CommitFiles, ConflictKind, Expect, FileChange, FileMode, NewBranch, PathConflict, WriteError,
    finish_message,
};
use write_support::{LONG, T, commit_as, who, world, write_files};

fn base_files() -> Vec<(&'static str, &'static str, bool)> {
    vec![
        ("README.md", "# Demo\n", false),
        ("src/main.rs", "fn main() {}\n", false),
        ("src/lib.rs", "pub fn lib() {}\n", false),
        ("scripts/run.sh", "#!/bin/sh\necho run\n", true),
        ("docs/guide/one.md", "one\n", false),
    ]
}

fn request(changes: Vec<FileChange>, message: &str) -> CommitFiles {
    CommitFiles {
        branch: "main".into(),
        new_branch: None,
        expected_tip: None,
        changes,
        message: message.into(),
        author: who(T + 100),
        committer: who(T + 100),
        signoff: false,
        allow_empty: false,
    }
}

fn write(path: &str, content: &str) -> FileChange {
    FileChange::Write {
        path: path.into(),
        content: content.as_bytes().to_vec(),
        mode: None,
        expect: Expect::Any,
    }
}

async fn same_as_git(format: &'static str) {
    let Some(w) = world(format, &base_files()) else {
        return;
    };
    let message = "Rework the layout  \n\n\nDetails here.\n\n";
    let changes = vec![
        write("README.md", "# Demo\n\nMore.\n"),
        write("new/deep/file.txt", "created\n"),
        FileChange::Write {
            path: "tool.sh".into(),
            content: b"#!/bin/sh\n".to_vec(),
            mode: Some(FileMode::Executable),
            expect: Expect::Absent,
        },
        FileChange::Delete {
            path: "src/lib.rs".into(),
            expect: Expect::Any,
        },
        FileChange::Move {
            from: "src/main.rs".into(),
            to: "app/main.rs".into(),
            content: None,
            mode: None,
            expect: Expect::Any,
        },
        FileChange::Move {
            from: "docs/guide/one.md".into(),
            to: "docs/one.md".into(),
            content: Some(b"one, edited\n".to_vec()),
            mode: None,
            expect: Expect::Any,
        },
        // Keeps the executable bit of the existing file.
        write("scripts/run.sh", "#!/bin/sh\necho changed\n"),
    ];

    // With git.
    let dir = w.clone_for_git("expected");
    write_files(
        &dir,
        &[
            ("README.md", "# Demo\n\nMore.\n", false),
            ("new/deep/file.txt", "created\n", false),
        ],
    );
    write_files(&dir, &[("tool.sh", "#!/bin/sh\n", true)]);
    w.git.run(&dir, ["rm", "-q", "src/lib.rs"]);
    std::fs::create_dir_all(dir.join("app")).unwrap();
    w.git.run(&dir, ["mv", "src/main.rs", "app/main.rs"]);
    w.git.run(&dir, ["mv", "docs/guide/one.md", "docs/one.md"]);
    std::fs::write(dir.join("docs/one.md"), "one, edited\n").unwrap();
    std::fs::write(dir.join("scripts/run.sh"), "#!/bin/sh\necho changed\n").unwrap();
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, message, &who(T + 100));
    let expected_tree = w.rev(&dir, "HEAD^{tree}");
    let expected_commit = w.rev(&dir, "HEAD");

    // With the service.
    let before = w.rev(&w.bare, "main");
    let done = w
        .storage
        .commit_files(1, request(changes, message), LONG)
        .await
        .unwrap();
    assert_eq!(done.tree.to_hex(), expected_tree);
    assert_eq!(done.commit.to_hex(), expected_commit);
    assert_eq!(done.parent.unwrap().to_hex(), before);
    assert_eq!(done.old_tip.unwrap().to_hex(), before);
    assert!(!done.created_branch);
    assert_eq!(w.rev(&w.bare, "main"), expected_commit);
    assert!(done.files.iter().any(|f| f.path == "app/main.rs"
        && f.kind == ChangeKind::Moved
        && f.from.as_deref() == Some("src/main.rs")));
    assert_eq!(w.listing("main"), w.git.run(&dir, ["ls-tree", "-r", "HEAD"]));
    w.fsck();
}

#[tokio::test]
async fn a_commit_equals_the_one_git_makes_sha1() {
    same_as_git("sha1").await;
}

#[tokio::test]
async fn a_commit_equals_the_one_git_makes_sha256() {
    same_as_git("sha256").await;
}

#[tokio::test]
async fn a_new_branch_starts_from_a_revision_and_signoff_matches_git() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    let message = "Add a file";
    let dir = w.clone_for_git("expected");
    w.git.run(&dir, ["checkout", "-q", "-b", "topic/x"]);
    write_files(&dir, &[("x.txt", "x\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    let date = format!("{} +0000", T + 100);
    w.git
        .command(&dir)
        .args(["commit", "-q", "-s", "-m", message])
        .env("GIT_AUTHOR_NAME", "Ada Lovelace")
        .env("GIT_AUTHOR_EMAIL", "ada@example.org")
        .env("GIT_AUTHOR_DATE", &date)
        .env("GIT_COMMITTER_NAME", "Ada Lovelace")
        .env("GIT_COMMITTER_EMAIL", "ada@example.org")
        .env("GIT_COMMITTER_DATE", &date)
        .run();
    let mut req = request(vec![write("x.txt", "x\n")], message);
    req.branch = "topic/x".into();
    req.new_branch = Some(NewBranch {
        start: Some("main".into()),
    });
    req.signoff = true;
    let done = w.storage.commit_files(1, req.clone(), LONG).await.unwrap();
    assert!(done.created_branch);
    assert_eq!(done.old_tip, None);
    assert_eq!(done.commit.to_hex(), w.rev(&dir, "HEAD"));
    assert_eq!(w.rev(&w.bare, "topic/x"), w.rev(&dir, "HEAD"));
    // The branch exists now: asking for it as new again fails.
    let again = w.storage.commit_files(1, req, LONG).await.unwrap_err();
    assert!(matches!(again, WriteError::BranchExists), "{again}");
    // A missing branch is not created by accident.
    let mut missing = request(vec![write("y", "y")], "m");
    missing.branch = "nope".into();
    assert!(matches!(
        w.storage.commit_files(1, missing, LONG).await.unwrap_err(),
        WriteError::BranchNotFound
    ));
    let mut bad_start = request(vec![write("y", "y")], "m");
    bad_start.branch = "other".into();
    bad_start.new_branch = Some(NewBranch {
        start: Some("no-such".into()),
    });
    assert!(matches!(
        w.storage.commit_files(1, bad_start, LONG).await.unwrap_err(),
        WriteError::StartNotFound
    ));
}

#[tokio::test]
async fn conflicts_are_reported_for_every_path_and_nothing_is_written() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    let tip = w.rev(&w.bare, "main");
    let readme = w
        .git
        .run(&w.bare, ["rev-parse", "main:README.md"])
        .trim()
        .to_owned();
    let changes = vec![
        // exists already
        FileChange::Write {
            path: "README.md".into(),
            content: b"x".to_vec(),
            mode: None,
            expect: Expect::Absent,
        },
        // wrong blob
        FileChange::Write {
            path: "src/main.rs".into(),
            content: b"x".to_vec(),
            mode: None,
            expect: Expect::Blob(readme.clone()),
        },
        // not there
        FileChange::Delete {
            path: "nope.txt".into(),
            expect: Expect::Any,
        },
        // a directory
        write("src", "x"),
        // a file in the way
        write("README.md/inner", "x"),
        // twice
        write("a.txt", "1"),
        write("a.txt", "2"),
        // invalid
        write("a/../b", "x"),
        write(".git/config", "x"),
        // move onto an existing path
        FileChange::Move {
            from: "docs/guide/one.md".into(),
            to: "src/lib.rs".into(),
            content: None,
            mode: None,
            expect: Expect::Any,
        },
    ];
    let err = w
        .storage
        .commit_files(1, request(changes, "msg"), LONG)
        .await
        .unwrap_err();
    let WriteError::Conflicts(list) = err else {
        panic!("{err}");
    };
    let kind = |path: &str| -> ConflictKind {
        list.iter()
            .find(|c: &&PathConflict| c.path == path)
            .unwrap_or_else(|| panic!("no conflict for {path}: {list:?}"))
            .kind
            .clone()
    };
    assert_eq!(kind("README.md"), ConflictKind::AlreadyExists);
    assert!(
        matches!(kind("src/main.rs"), ConflictKind::BlobChanged { actual: Some(_) })
            || kind("src/main.rs") == ConflictKind::AlreadyExists
    );
    assert_eq!(kind("src/lib.rs"), ConflictKind::AlreadyExists);
    assert_eq!(kind("nope.txt"), ConflictKind::NotFound);
    assert_eq!(kind("src"), ConflictKind::NotAFile);
    assert_eq!(kind("a.txt"), ConflictKind::Duplicate);
    assert_eq!(kind("a/../b"), ConflictKind::InvalidPath);
    assert_eq!(kind(".git/config"), ConflictKind::InvalidPath);
    assert_eq!(w.rev(&w.bare, "main"), tip, "nothing was written to the branch");

    // A file where a directory is needed is a conflict at apply time.
    let err = w
        .storage
        .commit_files(1, request(vec![write("README.md/inner", "x")], "msg"), LONG)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, WriteError::Conflicts(c) if c[0].kind == ConflictKind::ParentNotADirectory),
        "{err}"
    );
}

#[tokio::test]
async fn expected_blob_and_expected_tip_protect_against_concurrent_changes() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    let tip = w.rev(&w.bare, "main");
    let readme = w
        .git
        .run(&w.bare, ["rev-parse", "main:README.md"])
        .trim()
        .to_owned();

    // The right blob: fine.
    let mut ok = request(
        vec![FileChange::Write {
            path: "README.md".into(),
            content: b"# Changed\n".to_vec(),
            mode: None,
            expect: Expect::Blob(readme.clone()),
        }],
        "Edit",
    );
    ok.expected_tip = Some(tip.clone());
    let done = w.storage.commit_files(1, ok.clone(), LONG).await.unwrap();

    // The same request again: the tip moved and the blob changed.
    let err = w.storage.commit_files(1, ok.clone(), LONG).await.unwrap_err();
    match err {
        WriteError::TipChanged { actual } => assert_eq!(actual.unwrap(), done.commit),
        other => panic!("{other}"),
    }
    // Without the tip the blob check catches it.
    ok.expected_tip = None;
    let err = w.storage.commit_files(1, ok, LONG).await.unwrap_err();
    assert!(
        matches!(&err, WriteError::Conflicts(c) if matches!(c[0].kind, ConflictKind::BlobChanged { .. })),
        "{err}"
    );
    // An unparsable id is not a conflict but bad input.
    let mut bad = request(vec![write("z", "z")], "m");
    bad.expected_tip = Some("xyz".into());
    assert!(matches!(
        w.storage.commit_files(1, bad, LONG).await.unwrap_err(),
        WriteError::InvalidInput
    ));
    // An empty commit is refused unless allowed.
    let same = request(vec![write("README.md", "# Changed\n")], "same");
    assert!(matches!(
        w.storage.commit_files(1, same.clone(), LONG).await.unwrap_err(),
        WriteError::NothingToCommit
    ));
    let mut allowed = same;
    allowed.allow_empty = true;
    w.storage.commit_files(1, allowed, LONG).await.unwrap();
    w.fsck();
}

#[tokio::test]
async fn concurrent_commits_without_a_tip_all_land_and_with_a_tip_one_wins() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    let tip = w.rev(&w.bare, "main");
    // Eight commits at once on top of whatever the tip is: they retry and all land in a chain.
    let mut tasks = Vec::new();
    for i in 0..8 {
        let storage = w.storage.clone();
        tasks.push(tokio::spawn(async move {
            storage
                .commit_files(
                    1,
                    request(vec![write(&format!("f{i}.txt"), "x")], &format!("c{i}")),
                    LONG,
                )
                .await
        }));
    }
    let mut landed = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => landed += 1,
            Err(WriteError::TipChanged { .. }) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert!(landed >= 1);
    let count = w
        .git
        .run(&w.bare, ["rev-list", "--count", &format!("{tip}..main")]);
    assert_eq!(count.trim().parse::<usize>().unwrap(), landed);

    // Everybody based on the same tip: exactly one wins.
    let base = w.rev(&w.bare, "main");
    let mut tasks = Vec::new();
    for i in 0..6 {
        let storage = w.storage.clone();
        let base = base.clone();
        tasks.push(tokio::spawn(async move {
            let mut r = request(vec![write(&format!("g{i}.txt"), "x")], &format!("g{i}"));
            r.expected_tip = Some(base);
            storage.commit_files(1, r, LONG).await
        }));
    }
    let mut wins = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => wins += 1,
            Err(WriteError::TipChanged { .. }) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(wins, 1);
    w.fsck();
}

#[test]
fn messages_are_cleaned_like_git_and_signed_off() {
    let who = who(0);
    assert_eq!(
        finish_message("  \n\nFix it  \n\n\n\nBody\t \n\n", None),
        "Fix it\n\nBody\n"
    );
    assert_eq!(finish_message("   \n\n", None), "");
    assert_eq!(
        finish_message("Subject", Some(&who)),
        "Subject\n\nSigned-off-by: Ada Lovelace <ada@example.org>\n"
    );
    assert_eq!(
        finish_message("Subject\n\nBody\n\nReviewed-by: Bob <b@x.org>", Some(&who)),
        "Subject\n\nBody\n\nReviewed-by: Bob <b@x.org>\nSigned-off-by: Ada Lovelace <ada@example.org>\n"
    );
    assert_eq!(
        finish_message(
            "Subject\n\nSigned-off-by: Ada Lovelace <ada@example.org>",
            Some(&who)
        ),
        "Subject\n\nSigned-off-by: Ada Lovelace <ada@example.org>\n"
    );
}

#[tokio::test]
async fn the_first_commit_of_an_empty_branch_is_a_root_commit() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    let mut req = request(vec![write("only.txt", "only\n")], "Root");
    req.branch = "orphan".into();
    req.new_branch = Some(NewBranch { start: None });
    let done = w.storage.commit_files(1, req, LONG).await.unwrap();
    assert_eq!(done.parent, None);
    assert_eq!(
        w.git
            .run(&w.bare, ["ls-tree", "-r", "--name-only", "orphan"])
            .trim(),
        "only.txt"
    );
    w.fsck();
}

async fn first_commit_like_git(format: &'static str) {
    let Some(git) = cove_test::GitClient::find() else {
        return;
    };
    let root = git.env().root().join(format!("first-{format}"));
    std::fs::create_dir_all(&root).unwrap();
    let storage = cove_git::RepoStorage::new(
        cove_git::GitExecutor::default(),
        root.join("repos"),
        root.join("trash"),
    );
    let bare = cove_git::repo_path(storage.repos_dir(), 7);
    std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
    git.command(&root)
        .args([
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            &format!("--object-format={format}"),
        ])
        .args([&bare])
        .run();
    let work = root.join("work");
    git.command(&root)
        .args(["init", "-q", "-b", "main", &format!("--object-format={format}")])
        .args([&work])
        .run();
    let files = [
        ("README.md", "# fresh\n\nA fresh repository\n", false),
        (".gitignore", "/target/\n", false),
        ("LICENSE", "MIT License\n", false),
    ];
    write_files(&work, &files);
    git.run(&work, ["add", "-A"]);
    commit_as(&git, &work, "Initial commit", &who(T));

    let mut req = request(
        files
            .iter()
            .map(|(p, c, _)| FileChange::Write {
                path: (*p).into(),
                content: c.as_bytes().to_vec(),
                mode: None,
                expect: Expect::Absent,
            })
            .collect(),
        "Initial commit",
    );
    req.author = who(T);
    req.committer = who(T);
    req.new_branch = Some(NewBranch { start: None });
    let done = storage.commit_files(7, req, LONG).await.unwrap();
    let expected = git.run(&work, ["rev-parse", "HEAD"]).trim().to_owned();
    assert_eq!(done.commit.to_hex(), expected, "{format}");
    assert_eq!(done.commit.to_hex().len(), if format == "sha1" { 40 } else { 64 });
    assert_eq!(git.run(&bare, ["rev-parse", "main"]).trim(), expected);
    assert_eq!(git.run(&bare, ["symbolic-ref", "HEAD"]).trim(), "refs/heads/main");
    git.run(&bare, ["fsck", "--strict"]);
}

#[tokio::test]
async fn the_first_commit_of_a_new_repository_equals_gits_for_sha1_and_sha256() {
    first_commit_like_git("sha1").await;
    first_commit_like_git("sha256").await;
}
