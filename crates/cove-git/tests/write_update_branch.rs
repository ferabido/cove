//! Bringing a head branch up to date with its base (E11.12) against the git program: `git merge` of the base
//! into the head and `git rebase` onto the base give the same trees and, with the same identities, the same
//! commits as `RepoStorage::update_branch`. Conflicts, a moved head and a head that is up to date leave
//! nothing changed.

mod write_support;

use cove_git::write::{Identity, UpdateBranch, UpdateMethod, WriteError};
use write_support::{LONG, T, World, commit_as, world, write_files};

fn person(name: &str, seconds: i64) -> Identity {
    Identity {
        name: name.into(),
        email: format!("{}@example.org", name.to_lowercase().replace(' ', ".")),
        seconds,
        offset_minutes: 0,
    }
}

fn updater() -> Identity {
    person("Una Updater", T + 1_000)
}

fn base_files() -> Vec<(&'static str, &'static str, bool)> {
    vec![
        ("README.md", "# Demo\n", false),
        ("a.txt", "one\ntwo\nthree\n", false),
    ]
}

/// Feature: two commits; main: one commit after the branch point. `clash`: main edits the file that
/// feature edited too.
fn diverge(w: &World, clash: bool) {
    let dir = w.clone_for_git("work");
    w.git.run(&dir, ["checkout", "-q", "-b", "feature"]);
    write_files(&dir, &[("f1.txt", "feature one\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Add f1", &person("Ada Author", T + 10));
    write_files(&dir, &[("a.txt", "one\ntwo\nthree\nfour\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Edit a", &person("Bob Builder", T + 20));
    w.git.run(&dir, ["checkout", "-q", "main"]);
    if clash {
        write_files(&dir, &[("a.txt", "one\ntwo\nthree\nMAIN\n", false)]);
    } else {
        write_files(&dir, &[("m.txt", "main moved\n", false)]);
    }
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Main moves", &person("Ada Lovelace", T + 30));
    w.git.run(&dir, ["push", "-q", "origin", "main", "feature"]);
}

fn request(method: UpdateMethod) -> UpdateBranch {
    UpdateBranch {
        base_branch: "main".into(),
        head_branch: "feature".into(),
        method,
        expected_head: None,
        message: "Merge branch 'main' into feature".into(),
        committer: updater(),
    }
}

fn refs(w: &World) -> String {
    w.git
        .run(&w.bare, ["for-each-ref", "--format=%(refname) %(objectname)"])
}

fn git_as(w: &World, dir: &std::path::Path, who: &Identity, args: &[&str]) {
    w.git
        .command(dir)
        .args(args.iter().copied())
        .env("GIT_AUTHOR_NAME", &who.name)
        .env("GIT_AUTHOR_EMAIL", &who.email)
        .env("GIT_AUTHOR_DATE", format!("{} +0000", who.seconds))
        .env("GIT_COMMITTER_NAME", &who.name)
        .env("GIT_COMMITTER_EMAIL", &who.email)
        .env("GIT_COMMITTER_DATE", format!("{} +0000", who.seconds))
        .run();
}

async fn merge_like_git(format: &'static str) {
    let Some(w) = world(format, &base_files()) else {
        return;
    };
    diverge(&w, false);
    let dir = w.clone_for_git("expected");
    w.git
        .run(&dir, ["checkout", "-q", "-b", "feature", "origin/feature"]);
    w.git.run(&dir, ["fetch", "-q", "origin", "main"]);
    let message = request(UpdateMethod::Merge).message;
    git_as(
        &w,
        &dir,
        &updater(),
        &["merge", "-q", "--no-ff", "-m", &message, "FETCH_HEAD"],
    );
    let expected = w.rev(&dir, "HEAD");
    let main = w.rev(&w.bare, "main");
    let old = w.rev(&w.bare, "feature");

    let done = w
        .storage
        .update_branch(1, request(UpdateMethod::Merge), LONG)
        .await
        .unwrap();
    assert_eq!(done.commit.to_hex(), expected);
    assert_eq!(done.old_head.to_hex(), old);
    assert_eq!(done.base.to_hex(), main);
    assert_eq!(w.rev(&w.bare, "feature"), expected);
    assert_eq!(w.rev(&w.bare, "main"), main, "the base does not move");
    assert_eq!(w.rev(&w.bare, "feature^1"), old);
    assert_eq!(w.rev(&w.bare, "feature^2"), main);
    w.fsck();
}

#[tokio::test]
async fn a_merge_update_is_the_commit_git_makes() {
    merge_like_git("sha1").await;
    merge_like_git("sha256").await;
}

async fn rebase_like_git(format: &'static str) {
    let Some(w) = world(format, &base_files()) else {
        return;
    };
    diverge(&w, false);
    let dir = w.clone_for_git("expected");
    w.git
        .run(&dir, ["checkout", "-q", "-b", "feature", "origin/feature"]);
    git_as(&w, &dir, &updater(), &["rebase", "-q", "origin/main"]);
    let expected = w.rev(&dir, "HEAD");
    let main = w.rev(&w.bare, "main");

    let done = w
        .storage
        .update_branch(1, request(UpdateMethod::Rebase), LONG)
        .await
        .unwrap();
    assert_eq!(
        done.commit.to_hex(),
        expected,
        "the replayed commits equal git rebase"
    );
    assert_eq!(w.rev(&w.bare, "feature"), expected);
    assert_eq!(
        w.rev(&w.bare, "feature~2"),
        main,
        "two commits on top of the base"
    );
    assert_eq!(w.rev(&w.bare, "main"), main);
    w.fsck();
}

#[tokio::test]
async fn a_rebase_update_is_what_git_rebase_makes() {
    rebase_like_git("sha1").await;
    rebase_like_git("sha256").await;
}

#[tokio::test]
async fn conflicts_a_moved_head_and_an_up_to_date_head_change_nothing() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    diverge(&w, true);
    let before = refs(&w);
    for method in [UpdateMethod::Merge, UpdateMethod::Rebase] {
        match w
            .storage
            .update_branch(1, request(method), LONG)
            .await
            .unwrap_err()
        {
            WriteError::MergeConflicts { paths, total } => {
                assert_eq!(paths, vec!["a.txt".to_owned()]);
                assert_eq!(total, 1);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(refs(&w), before);
    }
    // A pinned head that is not the head.
    let mut req = request(UpdateMethod::Merge);
    req.expected_head = Some(w.rev(&w.bare, "main"));
    let error = w.storage.update_branch(1, req, LONG).await.unwrap_err();
    assert!(matches!(error, WriteError::HeadChanged { .. }), "{error:?}");
    // Missing branches.
    let mut req = request(UpdateMethod::Merge);
    req.head_branch = "nope".into();
    assert!(matches!(
        w.storage.update_branch(1, req, LONG).await.unwrap_err(),
        WriteError::HeadNotFound
    ));
    let mut req = request(UpdateMethod::Merge);
    req.base_branch = "nope".into();
    assert!(matches!(
        w.storage.update_branch(1, req, LONG).await.unwrap_err(),
        WriteError::BranchNotFound
    ));
    // The base is in the head: up to date.
    let mut req = request(UpdateMethod::Merge);
    req.base_branch = "feature".into();
    req.head_branch = "main".into();
    // main does not contain feature, but feature does not contain main either (clash): not up to date.
    assert!(matches!(
        w.storage.update_branch(1, req, LONG).await.unwrap_err(),
        WriteError::MergeConflicts { .. }
    ));
    assert_eq!(refs(&w), before);
}

#[tokio::test]
async fn a_head_that_is_behind_fast_forwards_and_a_head_with_the_base_inside_is_up_to_date() {
    let Some(w) = world("sha1", &base_files()) else {
        return;
    };
    let dir = w.clone_for_git("work");
    w.git.run(&dir, ["branch", "feature"]);
    write_files(&dir, &[("m.txt", "m\n", false)]);
    w.git.run(&dir, ["add", "-A"]);
    commit_as(&w.git, &dir, "Main", &person("Ada Author", T + 10));
    w.git.run(&dir, ["push", "-q", "origin", "main", "feature"]);
    let main = w.rev(&w.bare, "main");
    for method in [UpdateMethod::Merge, UpdateMethod::Rebase] {
        w.git.run(&w.bare, ["update-ref", "refs/heads/feature", "main~1"]);
        let done = w.storage.update_branch(1, request(method), LONG).await.unwrap();
        assert_eq!(done.commit.to_hex(), main, "behind: the head moves to the base");
        assert_eq!(w.rev(&w.bare, "feature"), main);
        let error = w
            .storage
            .update_branch(1, request(method), LONG)
            .await
            .unwrap_err();
        assert!(matches!(error, WriteError::NothingToMerge), "{error:?}");
    }
}
