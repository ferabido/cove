//! The patch service against the git program (E07.11): a corpus of patches made by `git diff`, applied with
//! `git apply --index` and with `RepoStorage::apply_patch`, gives the same tree and commit; patches that do
//! not apply are reported per file and hunk and change nothing.

mod write_support;

use cove_git::write::{ApplyPatch, CheckPatch, Patch, PatchFileStatus, WriteError};
use write_support::{LONG, T, commit_as, who, world, write_files};

fn base_files() -> Vec<(&'static str, String, bool)> {
    let long: String = (1..=40).map(|n| format!("line {n}\n")).collect();
    vec![
        ("README.md", "# Demo\n".into(), false),
        (
            "src/main.rs",
            "fn main() {\n    println!(\"hi\");\n}\n".into(),
            false,
        ),
        ("src/lib.rs", "pub fn lib() {}\n".into(), false),
        ("scripts/run.sh", "#!/bin/sh\necho run\n".into(), false),
        ("docs/long.txt", long, false),
        (
            "docs/old name.txt",
            "keep\nthis\ntext\nfor\nrename\ndetection\nplease\n".into(),
            false,
        ),
    ]
}

fn files_ref<'a>(files: &'a [(&'static str, String, bool)]) -> Vec<(&'static str, &'a str, bool)> {
    files.iter().map(|(p, c, x)| (*p, c.as_str(), *x)).collect()
}

fn patch_of(bytes: &str) -> Patch {
    Patch {
        bytes: bytes.as_bytes().to_vec(),
        strip: None,
        three_way: false,
    }
}

fn apply_request(patch: Patch, message: &str) -> ApplyPatch {
    ApplyPatch {
        patch,
        branch: "main".into(),
        new_branch: None,
        expected_tip: None,
        message: message.into(),
        author: who(T + 100),
        committer: who(T + 100),
        signoff: false,
        allow_partial: false,
        allow_empty: false,
    }
}

async fn corpus(format: &'static str) {
    let files = base_files();
    let Some(w) = world(format, &files_ref(&files)) else {
        return;
    };
    // Make the patch with git in a clone: edit, add, delete, rename with edit, mode change, several hunks.
    let maker = w.clone_for_git("maker");
    let long: String = (1..=40)
        .map(|n| match n {
            3 => "line three changed\n".to_owned(),
            20 => "line twenty changed\n".to_owned(),
            38 => "line 38 changed\n".to_owned(),
            n => format!("line {n}\n"),
        })
        .collect();
    write_files(
        &maker,
        &[
            ("README.md", "# Demo\n\nMore text.\n", false),
            ("docs/long.txt", &long, false),
            ("added/new file.txt", "brand new\n", false),
            ("tool.sh", "#!/bin/sh\n", true),
            (
                "docs/new name.txt",
                "keep\nthis\ntext\nfor\nrename\ndetection\nplease!\n",
                false,
            ),
        ],
    );
    std::fs::remove_file(maker.join("docs/old name.txt")).unwrap();
    std::fs::remove_file(maker.join("src/lib.rs")).unwrap();
    w.git.run(&maker, ["add", "-A"]);
    let diff = w.git.run(&maker, ["diff", "--cached", "-M", "--binary"]);
    assert!(diff.contains("rename from"), "{diff}");
    assert!(
        diff.contains("new mode") || diff.contains("new file mode 100755"),
        "{diff}"
    );

    // Expected: git apply --index and commit.
    let expect = w.clone_for_git("expect");
    let patch_file = w.root.join("corpus.patch");
    std::fs::write(&patch_file, &diff).unwrap();
    w.git
        .command(&expect)
        .args(["apply", "--index"])
        .args([&patch_file])
        .run();
    commit_as(&w.git, &expect, "Apply the corpus", &who(T + 100));

    // The dry run says everything applies.
    let report = w
        .storage
        .check_patch(
            1,
            CheckPatch {
                revision: Some("main".into()),
                patch: patch_of(&diff),
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(report.applies_cleanly(), "{report:?}");
    assert_eq!(report.files.len(), 6, "{report:?}");

    let done = w
        .storage
        .apply_patch(1, apply_request(patch_of(&diff), "Apply the corpus"), LONG)
        .await
        .unwrap();
    assert!(done.report.applies_cleanly());
    assert_eq!(
        done.committed.commit.to_hex(),
        w.rev(&expect, "HEAD"),
        "{format}: same commit as git"
    );
    assert_eq!(done.committed.tree.to_hex(), w.rev(&expect, "HEAD^{tree}"));
    assert_eq!(w.rev(&w.bare, "main"), w.rev(&expect, "HEAD"));
    let kinds: Vec<_> = done
        .committed
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.kind))
        .collect();
    use cove_git::write::ChangeKind::{Added, Deleted, Modified, Moved};
    assert!(kinds.contains(&("docs/new name.txt", Moved)), "{kinds:?}");
    assert!(kinds.contains(&("src/lib.rs", Deleted)), "{kinds:?}");
    assert!(kinds.contains(&("added/new file.txt", Added)), "{kinds:?}");
    assert!(kinds.contains(&("README.md", Modified)), "{kinds:?}");
    w.fsck();
}

#[tokio::test]
async fn a_corpus_of_patches_equals_git_apply_for_sha1_and_sha256() {
    corpus("sha1").await;
    corpus("sha256").await;
}

#[tokio::test]
async fn hunks_that_do_not_apply_are_reported_per_file_and_nothing_is_written() {
    let files = base_files();
    let Some(w) = world("sha1", &files_ref(&files)) else {
        return;
    };
    // A patch for the old README and long.txt; then the branch moves on so one file and one hunk clash.
    let maker = w.clone_for_git("maker");
    let long_edit: String = (1..=40)
        .map(|n| match n {
            2 => "line two (patch)\n".to_owned(),
            39 => "line 39 (patch)\n".to_owned(),
            n => format!("line {n}\n"),
        })
        .collect();
    write_files(
        &maker,
        &[
            ("README.md", "# Demo\n\nFrom the patch.\n", false),
            ("docs/long.txt", &long_edit, false),
            ("fresh.txt", "fresh\n", false),
        ],
    );
    w.git.run(&maker, ["add", "-A"]);
    let diff = w.git.run(&maker, ["diff", "--cached"]);

    // Meanwhile main changes README completely and line 39 of long.txt.
    let other = w.clone_for_git("other");
    let moved: String = (1..=40)
        .map(|n| {
            if n == 39 {
                "line 39 (someone else)\n".to_owned()
            } else {
                format!("line {n}\n")
            }
        })
        .collect();
    write_files(
        &other,
        &[
            ("README.md", "# Other\n", false),
            ("docs/long.txt", &moved, false),
        ],
    );
    w.git.run(&other, ["add", "-A"]);
    commit_as(&w.git, &other, "Someone else", &who(T + 50));
    w.git.run(&other, ["push", "-q", "origin", "main"]);
    let tip = w.rev(&w.bare, "main");

    let report = w
        .storage
        .check_patch(
            1,
            CheckPatch {
                revision: Some("main".into()),
                patch: patch_of(&diff),
            },
            LONG,
        )
        .await
        .unwrap();
    assert!(!report.applies_cleanly());
    let by_path = |p: &str| {
        report
            .files
            .iter()
            .find(|f| f.path.as_deref() == Some(p))
            .unwrap()
    };
    assert!(
        matches!(by_path("fresh.txt").status, PatchFileStatus::Applied),
        "{report:?}"
    );
    match &by_path("docs/long.txt").status {
        PatchFileStatus::Rejected(hunks) => {
            assert_eq!(hunks.len(), 1, "{hunks:?}");
            assert_eq!(hunks[0].number, 2);
            assert!(hunks[0].text.contains("line 39 (patch)"), "{}", hunks[0].text);
        }
        other => panic!("{other:?}"),
    }
    assert!(
        matches!(
            by_path("README.md").status,
            PatchFileStatus::Rejected(_) | PatchFileStatus::Failed(_)
        ),
        "{report:?}"
    );

    // A strict apply fails with the same report and writes nothing.
    let err = w
        .storage
        .apply_patch(1, apply_request(patch_of(&diff), "Try it"), LONG)
        .await
        .unwrap_err();
    let WriteError::PatchFailed(failed) = err else {
        panic!("{err:?}")
    };
    assert!(!failed.applies_cleanly());
    assert_eq!(w.rev(&w.bare, "main"), tip);

    // allow_partial commits what applies.
    let mut partial = apply_request(patch_of(&diff), "Partly");
    partial.allow_partial = true;
    let done = w.storage.apply_patch(1, partial, LONG).await.unwrap();
    assert!(!done.report.applies_cleanly());
    let listing = w.listing("main");
    assert!(listing.contains("fresh.txt"));
    let long = w.git.run(&w.bare, ["show", "main:docs/long.txt"]);
    assert!(
        long.contains("line two (patch)") && long.contains("line 39 (someone else)"),
        "{long}"
    );
    w.fsck();
}

#[tokio::test]
async fn bad_patches_and_stale_tips_are_refused() {
    let files = base_files();
    let Some(w) = world("sha1", &files_ref(&files)) else {
        return;
    };
    let tip = w.rev(&w.bare, "main");
    let err = w
        .storage
        .apply_patch(1, apply_request(patch_of("this is not a patch\n"), "x"), LONG)
        .await
        .unwrap_err();
    assert!(
        matches!(err, WriteError::PatchInvalid(_) | WriteError::PatchFailed(_)),
        "{err:?}"
    );
    assert_eq!(w.rev(&w.bare, "main"), tip);

    let diff = "--- a/README.md\n+++ b/README.md\n@@ -1 +1,2 @@\n # Demo\n+more\n";
    let mut stale = apply_request(patch_of(diff), "stale");
    stale.expected_tip = Some("0".repeat(40));
    assert!(matches!(
        w.storage.apply_patch(1, stale, LONG).await.unwrap_err(),
        WriteError::TipChanged { .. }
    ));
    let ok = w
        .storage
        .apply_patch(1, apply_request(patch_of(diff), "plain diff"), LONG)
        .await
        .unwrap();
    assert_eq!(w.git.run(&w.bare, ["show", "main:README.md"]), "# Demo\nmore\n");
    assert_eq!(ok.committed.parent.unwrap().to_hex(), tip);
}
