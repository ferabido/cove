//! The merge styles of pull requests against the git program (E11.4): the same merge made with `git merge
//! --no-ff`, `git merge --squash` + `git commit`, `git rebase` and `git merge --ff-only` and with
//! `RepoStorage::merge_branches` gives the same tree and, with the same identities and times, the same
//! commits. A base that moved, conflicts and the deletion of the head branch leave nothing half done.

mod write_support;

use cove_git::write::{Identity, MergeBranches, MergeStyle, WriteError};
use write_support::{LONG, T, World, commit_as, world, write_files};

fn person(name: &str, seconds: i64) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{}@example.org", name.to_lowercase().replace(' ', ".")),
        seconds,
        offset_minutes: 0,
    }
}

fn merger() -> Identity {
    person("Mona Merger", T + 1_000)
}

fn base_files() -> Vec<(&'static str, &'static str, bool)> {
    vec![
        ("README.md", "# Demo\n", false),
        ("a.txt", "one\ntwo\nthree\n", false),
    ]
}

/// `git commit` with separate author and committer.
fn commit_by(w: &World, dir: &std::path::Path, message: &str, author: &Identity, committer: &Identity) {
    w.git
        .command(dir)
        .args(["commit", "-q", "--allow-empty", "-m", message])
        .env("GIT_AUTHOR_NAME", &author.name)
        .env("GIT_AUTHOR_EMAIL", &author.email)
        .env("GIT_AUTHOR_DATE", format!("{} +0000", author.seconds))
        .env("GIT_COMMITTER_NAME", &committer.name)
        .env("GIT_COMMITTER_EMAIL", &committer.email)
        .env("GIT_COMMITTER_DATE", format!("{} +0000", committer.seconds))
        .run();
}

/// Feature: two commits by two authors; main: one commit after the branch point. Everything pushed to the
/// bare repository.
fn diverge(w: &World) {
    let dir = w.clone_for_git("work");
    w.git.run(&dir, ["checkout", "-q", "-b", "feature"]);
    write_files(&dir, &[("f1.txt", "feature one\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Add f1", &person("Ada Author", T + 10));
    write_files(
        &dir,
        &[
            ("f2.txt", "feature two\n", false),
            ("a.txt", "one\ntwo\nthree\nfour\n", false),
        ],
    );
    w.git.run(&dir, ["add", "-A"]);
    commit_as(
        &w.git,
        &dir,
        "Add f2\n\nWith a body.",
        &person("Bob Builder", T + 20),
    );
    w.git.run(&dir, ["checkout", "-q", "main"]);
    write_files(&dir, &[("m.txt", "main moved\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Main moves", &person("Ada Lovelace", T + 30));
    w.git.run(&dir, ["push", "-q", "origin", "main", "feature"]);
}

fn request(style: MergeStyle) -> MergeBranches {
    MergeBranches {
        base_branch: "main".into(),
        head_branch: "feature".into(),
        head_ref: None,
        style,
        expected_base: None,
        expected_head: None,
        message: "Merge pull request 'Feature' (#1) from feature into main".into(),
        author: person("Pat Author", T + 500),
        committer: merger(),
        delete_head: false,
    }
}

fn refs(w: &World) -> String {
    w.git
        .run(&w.bare, ["for-each-ref", "--format=%(refname) %(objectname)"])
}

async fn merge_commit_like_git(format: &'static str) {
    let Some(w) = world(format, &base_files()) else {
        return;
    };
    diverge(&w);
    let dir = w.clone_for_git("expected");
    w.git.run(&dir, ["fetch", "-q", "origin", "feature"]);
    let m = merger();
    w.git
        .command(&dir)
        .args([
            "merge",
            "-q",
            "--no-ff",
            "-m",
            &request(MergeStyle::Merge).message,
            "FETCH_HEAD",
        ])
        .env("GIT_AUTHOR_NAME", &m.name)
        .env("GIT_AUTHOR_EMAIL", &m.email)
        .env("GIT_AUTHOR_DATE", format!("{} +0000", m.seconds))
        .env("GIT_COMMITTER_NAME", &m.name)
        .env("GIT_COMMITTER_EMAIL", &m.email)
        .env("GIT_COMMITTER_DATE", format!("{} +0000", m.seconds))
        .run();
    let expected = w.rev(&dir, "HEAD");
    let old_base = w.rev(&w.bare, "main");
    let feature = w.rev(&w.bare, "feature");

    let done = w
        .storage
        .merge_branches(1, request(MergeStyle::Merge), LONG)
        .await
        .unwrap();
    assert_eq!(done.commit.to_hex(), expected);
    assert_eq!(done.tree.to_hex(), w.rev(&dir, "HEAD^{tree}"));
    assert_eq!(done.old_base.to_hex(), old_base);
    assert_eq!(done.head.to_hex(), feature);
    assert!(done.moved && !done.head_deleted);
    assert_eq!(w.rev(&w.bare, "main"), expected);
    assert_eq!(w.rev(&w.bare, "feature"), feature, "the head branch stays");
    w.fsck();
}

#[tokio::test]
async fn a_merge_commit_is_the_commit_git_makes() {
    merge_commit_like_git("sha1").await;
    merge_commit_like_git("sha256").await;
}

async fn squash_like_git(format: &'static str) {
    let Some(w) = world(format, &base_files()) else {
        return;
    };
    diverge(&w);
    let dir = w.clone_for_git("expected");
    w.git.run(&dir, ["fetch", "-q", "origin", "feature"]);
    w.git.run(&dir, ["merge", "-q", "--squash", "FETCH_HEAD"]);
    let mut req = request(MergeStyle::Squash);
    req.message = "Feature (#1)\n\n* Add f1\n* Add f2".into();
    commit_by(&w, &dir, &req.message, &req.author, &req.committer);
    let expected = w.rev(&dir, "HEAD");

    let done = w.storage.merge_branches(1, req, LONG).await.unwrap();
    assert_eq!(done.commit.to_hex(), expected);
    assert_eq!(done.tree.to_hex(), w.rev(&dir, "HEAD^{tree}"));
    assert_eq!(w.rev(&w.bare, "main"), expected);
    // One parent: the old base.
    assert_eq!(w.rev(&w.bare, "main^"), done.old_base.to_hex());
    w.fsck();
}

#[tokio::test]
async fn a_squash_is_the_commit_git_makes() {
    squash_like_git("sha1").await;
    squash_like_git("sha256").await;
}

async fn rebase_like_git(format: &'static str) {
    let Some(w) = world(format, &base_files()) else {
        return;
    };
    diverge(&w);
    let dir = w.clone_for_git("expected");
    w.git.run(&dir, ["fetch", "-q", "origin", "feature"]);
    w.git.run(&dir, ["checkout", "-q", "-b", "feature", "FETCH_HEAD"]);
    let m = merger();
    w.git
        .command(&dir)
        .args(["rebase", "-q", "main"])
        .env("GIT_COMMITTER_NAME", &m.name)
        .env("GIT_COMMITTER_EMAIL", &m.email)
        .env("GIT_COMMITTER_DATE", format!("{} +0000", m.seconds))
        .env("GIT_AUTHOR_NAME", &m.name)
        .env("GIT_AUTHOR_EMAIL", &m.email)
        .run();
    let expected = w.rev(&dir, "HEAD");
    let old_base = w.rev(&w.bare, "main");

    let done = w
        .storage
        .merge_branches(1, request(MergeStyle::Rebase), LONG)
        .await
        .unwrap();
    assert_eq!(
        done.commit.to_hex(),
        expected,
        "the replayed commits equal git rebase"
    );
    assert_eq!(done.tree.to_hex(), w.rev(&dir, "HEAD^{tree}"));
    assert_eq!(w.rev(&w.bare, "main"), expected);
    assert_eq!(
        w.rev(&w.bare, "main~2"),
        old_base,
        "two commits on top of the old base"
    );
    assert_eq!(
        w.git.run(&w.bare, ["log", "--format=%an|%cn|%s", "main~2..main"]),
        "Bob Builder|Mona Merger|Add f2\nAda Author|Mona Merger|Add f1\n"
    );
    w.fsck();
}

#[tokio::test]
async fn a_rebase_is_what_git_rebase_makes() {
    rebase_like_git("sha1").await;
    rebase_like_git("sha256").await;
}

#[tokio::test]
async fn a_fast_forward_moves_the_base_to_the_head_and_only_then() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    // A feature branch on top of main, main untouched.
    let dir = w.clone_for_git("work");
    w.git.run(&dir, ["checkout", "-q", "-b", "feature"]);
    write_files(&dir, &[("f1.txt", "feature one\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Add f1", &person("Ada Author", T + 10));
    w.git.run(&dir, ["push", "-q", "origin", "feature"]);
    let feature = w.rev(&w.bare, "feature");
    let done = w
        .storage
        .merge_branches(1, request(MergeStyle::FastForwardOnly), LONG)
        .await
        .unwrap();
    assert_eq!(done.commit.to_hex(), feature);
    assert_eq!(w.rev(&w.bare, "main"), feature);

    // Once the base has a commit the head lacks, it is no fast-forward.
    let dir = w.clone_for_git("again");
    w.git.run(&dir, ["checkout", "-q", "-b", "other", "main"]);
    write_files(&dir, &[("o.txt", "other\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Other", &person("Ada Author", T + 40));
    w.git.run(&dir, ["checkout", "-q", "main"]);
    write_files(&dir, &[("m.txt", "m\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Main", &person("Ada Author", T + 41));
    w.git.run(&dir, ["push", "-q", "origin", "main", "other"]);
    let before = refs(&w);
    let mut req = request(MergeStyle::FastForwardOnly);
    req.head_branch = "other".into();
    let error = w.storage.merge_branches(1, req, LONG).await.unwrap_err();
    assert!(matches!(error, WriteError::NotFastForward), "{error:?}");
    assert_eq!(refs(&w), before);
}

#[tokio::test]
async fn a_base_that_moved_fails_cleanly_for_every_style() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    diverge(&w);
    let seen = w.rev(&w.bare, "main");
    // A concurrent push to the base.
    let dir = w.clone_for_git("racer");
    write_files(&dir, &[("race.txt", "race\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Race", &person("Ada Lovelace", T + 50));
    w.git.run(&dir, ["push", "-q", "origin", "main"]);
    let before = refs(&w);
    for style in [
        MergeStyle::Merge,
        MergeStyle::Squash,
        MergeStyle::Rebase,
        MergeStyle::FastForwardOnly,
    ] {
        let mut req = request(style);
        req.expected_base = Some(seen.clone());
        req.delete_head = true;
        let error = w.storage.merge_branches(1, req, LONG).await.unwrap_err();
        match error {
            WriteError::TipChanged { actual } => {
                assert_eq!(actual.unwrap().to_hex(), w.rev(&w.bare, "main"));
            }
            other => panic!("{style:?}: {other:?}"),
        }
        assert_eq!(refs(&w), before, "{style:?} changed a reference");
    }
    // The head moved.
    let mut req = request(MergeStyle::Merge);
    req.expected_head = Some(seen.clone());
    let error = w.storage.merge_branches(1, req, LONG).await.unwrap_err();
    assert!(matches!(error, WriteError::HeadChanged { .. }), "{error:?}");
    assert_eq!(refs(&w), before);
}

#[tokio::test]
async fn conflicts_are_listed_and_nothing_moves() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    let dir = w.clone_for_git("work");
    w.git.run(&dir, ["checkout", "-q", "-b", "feature"]);
    write_files(&dir, &[("a.txt", "one\nTWO\nthree\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Feature edit", &person("Ada Author", T + 10));
    w.git.run(&dir, ["checkout", "-q", "main"]);
    write_files(&dir, &[("a.txt", "one\nzwei\nthree\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Main edit", &person("Ada Lovelace", T + 30));
    w.git.run(&dir, ["push", "-q", "origin", "main", "feature"]);
    let before = refs(&w);
    for style in [MergeStyle::Merge, MergeStyle::Squash, MergeStyle::Rebase] {
        let error = w
            .storage
            .merge_branches(1, request(style), LONG)
            .await
            .unwrap_err();
        match error {
            WriteError::MergeConflicts { paths, total } => {
                assert_eq!(paths, vec!["a.txt".to_owned()], "{style:?}");
                assert_eq!(total, 1);
            }
            other => panic!("{style:?}: {other:?}"),
        }
        assert_eq!(refs(&w), before);
    }
}

#[tokio::test]
async fn deleting_the_head_branch_is_part_of_the_same_transaction() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    diverge(&w);
    let mut req = request(MergeStyle::Merge);
    req.delete_head = true;
    let done = w.storage.merge_branches(1, req, LONG).await.unwrap();
    assert!(done.head_deleted);
    assert_eq!(w.rev(&w.bare, "main"), done.commit.to_hex());
    assert!(
        w.git
            .output(&w.bare, ["rev-parse", "--verify", "-q", "refs/heads/feature"])
            .status()
            .code()
            != Some(0)
    );

    // The branch HEAD points at is never deleted: the merge refuses before it writes a reference.
    let w2 = world("sha1", &base_files()).unwrap();
    diverge(&w2);
    let before = refs(&w2);
    let mut req = request(MergeStyle::Merge);
    req.base_branch = "feature".into();
    req.head_branch = "main".into();
    req.delete_head = true;
    let error = w2.storage.merge_branches(1, req, LONG).await.unwrap_err();
    assert!(matches!(error, WriteError::IsHead), "{error:?}");
    assert_eq!(refs(&w2), before);
}

#[tokio::test]
async fn nothing_to_merge_and_missing_branches_are_reported() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    diverge(&w);
    w.storage
        .merge_branches(1, request(MergeStyle::Merge), LONG)
        .await
        .unwrap();
    let before = refs(&w);
    let error = w
        .storage
        .merge_branches(1, request(MergeStyle::Merge), LONG)
        .await
        .unwrap_err();
    assert!(matches!(error, WriteError::NothingToMerge), "{error:?}");
    assert_eq!(refs(&w), before);
    let mut req = request(MergeStyle::Merge);
    req.head_branch = "missing".into();
    assert!(matches!(
        w.storage.merge_branches(1, req, LONG).await.unwrap_err(),
        WriteError::HeadNotFound
    ));
    let mut req = request(MergeStyle::Merge);
    req.base_branch = "missing".into();
    assert!(matches!(
        w.storage.merge_branches(1, req, LONG).await.unwrap_err(),
        WriteError::BranchNotFound
    ));
}
