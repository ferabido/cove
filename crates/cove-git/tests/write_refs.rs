//! The branch and tag service against the git program (E07.9): the references it leaves are the ones git
//! makes, and a concurrent update fails cleanly.

mod write_support;

use cove_git::write::{Annotation, CreateBranch, CreateTag, DeleteRef, RenameBranch, WriteError};
use write_support::{LONG, T, who, world};

fn files() -> Vec<(&'static str, &'static str, bool)> {
    vec![
        ("README.md", "# Demo\n", false),
        ("src/main.rs", "fn main() {}\n", false),
    ]
}

fn branch(name: &str, start: &str) -> CreateBranch {
    CreateBranch {
        name: name.into(),
        start: start.into(),
    }
}

fn refs(w: &write_support::World) -> String {
    w.git.run(
        &w.bare,
        ["for-each-ref", "--format=%(refname) %(objectname) %(objecttype)"],
    )
}

#[tokio::test]
async fn branches_are_created_renamed_and_deleted_like_git_does() {
    for format in ["sha1", "sha256"] {
        let Some(w) = world(format, &files()) else {
            return;
        };
        let tip = w.rev(&w.bare, "main");
        let made = w
            .storage
            .create_branch(1, branch("topic/one", "main"), LONG)
            .await
            .unwrap();
        assert_eq!(made.reference, "refs/heads/topic/one");
        assert_eq!(made.old, None);
        assert_eq!(made.new.unwrap().to_hex(), tip);
        // Another start point: a commit id.
        w.storage
            .create_branch(1, branch("from-id", &tip), LONG)
            .await
            .unwrap();
        assert_eq!(
            refs(&w),
            format!(
                "refs/heads/from-id {tip} commit\nrefs/heads/main {tip} commit\nrefs/heads/topic/one {tip} commit\n"
            )
        );

        // Errors.
        assert!(matches!(
            w.storage
                .create_branch(1, branch("topic/one", "main"), LONG)
                .await
                .unwrap_err(),
            WriteError::BranchExists
        ));
        assert!(matches!(
            w.storage
                .create_branch(1, branch("x", "no-such"), LONG)
                .await
                .unwrap_err(),
            WriteError::StartNotFound
        ));
        for bad in ["a..b", "a b", "x.lock", "a/"] {
            assert!(
                matches!(
                    w.storage
                        .create_branch(1, branch(bad, "main"), LONG)
                        .await
                        .unwrap_err(),
                    WriteError::InvalidName
                ),
                "{bad}"
            );
        }
        assert!(matches!(
            w.storage
                .create_branch(1, branch("topic", "main"), LONG)
                .await
                .unwrap_err(),
            WriteError::NameConflict
        ));
        assert!(matches!(
            w.storage
                .create_branch(1, branch("topic/one/deeper", "main"), LONG)
                .await
                .unwrap_err(),
            WriteError::NameConflict
        ));

        // Rename a branch; the old name is gone, the new one holds the tip.
        let renamed = w
            .storage
            .rename_branch(
                1,
                RenameBranch {
                    from: "topic/one".into(),
                    to: "topic/two".into(),
                    expected: Some(tip.clone()),
                    move_head: false,
                },
                LONG,
            )
            .await
            .unwrap();
        assert_eq!(renamed.reference, "refs/heads/topic/two");
        assert_eq!(w.rev(&w.bare, "topic/two"), tip);
        assert!(
            !w.git
                .output(&w.bare, ["rev-parse", "--verify", "-q", "refs/heads/topic/one"])
                .success()
        );
        // Renaming onto an existing name, a missing branch, a stale expectation.
        let rename = |from: &str, to: &str, expected: Option<&str>| RenameBranch {
            from: from.into(),
            to: to.into(),
            expected: expected.map(str::to_owned),
            move_head: true,
        };
        assert!(matches!(
            w.storage
                .rename_branch(1, rename("topic/two", "from-id", None), LONG)
                .await
                .unwrap_err(),
            WriteError::BranchExists
        ));
        assert!(matches!(
            w.storage
                .rename_branch(1, rename("nope", "x", None), LONG)
                .await
                .unwrap_err(),
            WriteError::BranchNotFound
        ));
        let stale = "1".repeat(tip.len());
        assert!(matches!(
            w.storage
                .rename_branch(1, rename("topic/two", "x", Some(&stale)), LONG)
                .await
                .unwrap_err(),
            WriteError::TipChanged { .. }
        ));
        // The default branch cannot be deleted; renaming it moves HEAD with it.
        assert!(matches!(
            w.storage
                .delete_branch(
                    1,
                    DeleteRef {
                        name: "main".into(),
                        expected: None
                    },
                    LONG
                )
                .await
                .unwrap_err(),
            WriteError::IsHead
        ));
        w.storage
            .rename_branch(1, rename("main", "trunk", None), LONG)
            .await
            .unwrap();
        assert_eq!(
            w.git.run(&w.bare, ["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/trunk"
        );
        assert_eq!(w.rev(&w.bare, "HEAD"), tip);

        // Delete with a wrong and then the right expectation.
        let err = w
            .storage
            .delete_branch(
                1,
                DeleteRef {
                    name: "from-id".into(),
                    expected: Some(stale),
                },
                LONG,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, WriteError::TipChanged { actual: Some(_) }), "{err}");
        let gone = w
            .storage
            .delete_branch(
                1,
                DeleteRef {
                    name: "from-id".into(),
                    expected: Some(tip.clone()),
                },
                LONG,
            )
            .await
            .unwrap();
        assert_eq!(gone.old.unwrap().to_hex(), tip);
        assert_eq!(gone.new, None);
        assert!(matches!(
            w.storage
                .delete_branch(
                    1,
                    DeleteRef {
                        name: "from-id".into(),
                        expected: None
                    },
                    LONG
                )
                .await
                .unwrap_err(),
            WriteError::BranchNotFound
        ));
        assert_eq!(
            refs(&w),
            format!("refs/heads/topic/two {tip} commit\nrefs/heads/trunk {tip} commit\n")
        );
        w.fsck();
    }
}

#[tokio::test]
async fn tags_equal_the_ones_git_makes() {
    for format in ["sha1", "sha256"] {
        let Some(w) = world(format, &files()) else {
            return;
        };
        let tip = w.rev(&w.bare, "main");
        let tagger = who(T + 500);

        // The same tags made by git in a clone.
        let dir = w.clone_for_git("expected");
        w.git.run(&dir, ["tag", "light", "main"]);
        w.git
            .command(&dir)
            .args(["tag", "-a", "release/v1", "main", "-m", "Release one"])
            .env("GIT_COMMITTER_NAME", &tagger.name)
            .env("GIT_COMMITTER_EMAIL", &tagger.email)
            .env("GIT_COMMITTER_DATE", format!("{} +0000", tagger.seconds))
            .run();

        let light = w
            .storage
            .create_tag(
                1,
                CreateTag {
                    name: "light".into(),
                    target: "main".into(),
                    annotation: None,
                },
                LONG,
            )
            .await
            .unwrap();
        assert_eq!(light.new.unwrap().to_hex(), tip);
        let annotated = w
            .storage
            .create_tag(
                1,
                CreateTag {
                    name: "release/v1".into(),
                    target: "main".into(),
                    annotation: Some(Annotation {
                        message: "Release one\n\n".into(),
                        tagger: tagger.clone(),
                    }),
                },
                LONG,
            )
            .await
            .unwrap();
        assert_eq!(annotated.commit.unwrap().to_hex(), tip);
        assert_eq!(w.rev(&w.bare, "refs/tags/light"), w.rev(&dir, "refs/tags/light"));
        assert_eq!(
            w.rev(&w.bare, "refs/tags/release/v1"),
            w.rev(&dir, "refs/tags/release/v1")
        );
        assert_eq!(
            annotated.new.unwrap().to_hex(),
            w.rev(&dir, "refs/tags/release/v1")
        );
        assert_eq!(
            w.git
                .run(&w.bare, ["cat-file", "-t", "refs/tags/release/v1"])
                .trim(),
            "tag"
        );

        // Errors.
        let again = w
            .storage
            .create_tag(
                1,
                CreateTag {
                    name: "light".into(),
                    target: "main".into(),
                    annotation: None,
                },
                LONG,
            )
            .await
            .unwrap_err();
        assert!(matches!(again, WriteError::TagExists), "{again}");
        let empty = w
            .storage
            .create_tag(
                1,
                CreateTag {
                    name: "empty".into(),
                    target: "main".into(),
                    annotation: Some(Annotation {
                        message: " \n".into(),
                        tagger: tagger.clone(),
                    }),
                },
                LONG,
            )
            .await
            .unwrap_err();
        assert!(matches!(empty, WriteError::InvalidInput), "{empty}");
        assert!(matches!(
            w.storage
                .create_tag(
                    1,
                    CreateTag {
                        name: "t".into(),
                        target: "zzz".into(),
                        annotation: None
                    },
                    LONG
                )
                .await
                .unwrap_err(),
            WriteError::StartNotFound
        ));
        assert!(matches!(
            w.storage
                .create_tag(
                    1,
                    CreateTag {
                        name: "bad..name".into(),
                        target: "main".into(),
                        annotation: None
                    },
                    LONG
                )
                .await
                .unwrap_err(),
            WriteError::InvalidName
        ));

        // Delete: a stale expectation, then the tag object of the annotated tag, then nothing is left.
        let stale = "2".repeat(tip.len());
        assert!(matches!(
            w.storage
                .delete_tag(
                    1,
                    DeleteRef {
                        name: "release/v1".into(),
                        expected: Some(stale)
                    },
                    LONG
                )
                .await
                .unwrap_err(),
            WriteError::TipChanged { .. }
        ));
        let object = w.rev(&w.bare, "refs/tags/release/v1");
        let gone = w
            .storage
            .delete_tag(
                1,
                DeleteRef {
                    name: "release/v1".into(),
                    expected: Some(object),
                },
                LONG,
            )
            .await
            .unwrap();
        assert_eq!(
            gone.commit.unwrap().to_hex(),
            tip,
            "the deleted tag's commit is reported"
        );
        w.storage
            .delete_tag(
                1,
                DeleteRef {
                    name: "light".into(),
                    expected: None,
                },
                LONG,
            )
            .await
            .unwrap();
        assert!(matches!(
            w.storage
                .delete_tag(
                    1,
                    DeleteRef {
                        name: "light".into(),
                        expected: None
                    },
                    LONG
                )
                .await
                .unwrap_err(),
            WriteError::TagNotFound
        ));
        assert_eq!(refs(&w), format!("refs/heads/main {tip} commit\n"));
        w.fsck();
    }
}

#[tokio::test]
async fn concurrent_creations_and_deletions_fail_cleanly() {
    let Some(w) = world("sha1", &files()) else {
        return;
    };
    // Eight creators of one branch: one wins, seven see "exists".
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let storage = w.storage.clone();
        tasks.push(tokio::spawn(async move {
            storage.create_branch(1, branch("race", "main"), LONG).await
        }));
    }
    let (mut won, mut lost) = (0, 0);
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => won += 1,
            Err(WriteError::BranchExists) => lost += 1,
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!((won, lost), (1, 7));

    // Eight tag creators.
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let storage = w.storage.clone();
        tasks.push(tokio::spawn(async move {
            storage
                .create_tag(
                    1,
                    CreateTag {
                        name: "v1".into(),
                        target: "main".into(),
                        annotation: None,
                    },
                    LONG,
                )
                .await
        }));
    }
    let mut won = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => won += 1,
            Err(WriteError::TagExists) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(won, 1);

    // Eight deleters of one branch: one wins, the rest see "not found".
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let storage = w.storage.clone();
        tasks.push(tokio::spawn(async move {
            storage
                .delete_branch(
                    1,
                    DeleteRef {
                        name: "race".into(),
                        expected: None,
                    },
                    LONG,
                )
                .await
        }));
    }
    let mut won = 0;
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => won += 1,
            Err(WriteError::BranchNotFound | WriteError::TipChanged { .. }) => {}
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(won, 1);

    // A branch moved under a deleter that read the old tip.
    let old = w.rev(&w.bare, "main");
    w.storage
        .create_branch(1, branch("moving", "main"), LONG)
        .await
        .unwrap();
    w.git.run(
        &w.bare,
        ["update-ref", "refs/heads/moving", &w.rev(&w.bare, "main")],
    );
    let c = cove_git::write::CommitFiles {
        branch: "moving".into(),
        new_branch: None,
        expected_tip: None,
        changes: vec![cove_git::write::FileChange::Write {
            path: "x".into(),
            content: b"x".to_vec(),
            mode: None,
            expect: cove_git::write::Expect::Any,
        }],
        message: "move".into(),
        author: who(T),
        committer: who(T),
        signoff: false,
        allow_empty: false,
    };
    w.storage.commit_files(1, c, LONG).await.unwrap();
    let err = w
        .storage
        .delete_branch(
            1,
            DeleteRef {
                name: "moving".into(),
                expected: Some(old),
            },
            LONG,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, WriteError::TipChanged { actual: Some(_) }), "{err}");
    w.fsck();
}
