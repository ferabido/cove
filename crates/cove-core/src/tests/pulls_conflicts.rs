//! Resolving the conflicts of a pull request (E11.35).

use super::pulls::{World, commit_to, put};
use crate::Error;
use crate::code::{self, ReadFile};
use crate::issues::IssueRef;
use crate::pulls::{self, FileResolution, Mergeability, ResolutionChoice, ResolveConflicts};
use crate::repos::RepoRef;

async fn file(w: &World, rev: &str, path: &str) -> Option<String> {
    code::read_file(
        w.ctx(),
        &w.alice,
        ReadFile {
            repo: RepoRef::name("alice", "demo"),
            rev: Some(rev.to_owned()),
            path: path.to_owned(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .ok()
    .and_then(|f| f.text)
}

async fn conflicting() -> World {
    let w = World::new().await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("main"),
        vec![put("a.txt", "one\nFEATURE\nthree\n"), put("z.txt", "feature z\n")],
        "Feature edits",
    )
    .await;
    w.open("feature").await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "main",
        None,
        vec![put("a.txt", "one\nMAIN\nthree\n"), put("z.txt", "main z\n")],
        "Main edits",
    )
    .await;
    w
}

fn input(w: &World, head: Option<String>, files: Vec<FileResolution>) -> ResolveConflicts {
    ResolveConflicts {
        pull: IssueRef::new(w.repo.clone(), 1),
        expected_head: head,
        files,
        message: None,
    }
}

fn choose(path: &str, choice: ResolutionChoice, content: Option<&str>) -> FileResolution {
    FileResolution {
        path: path.into(),
        choice,
        content: content.map(str::to_owned),
    }
}

#[tokio::test]
async fn two_conflicted_files_are_listed_and_resolved_with_a_merge_commit_on_the_head() {
    let w = conflicting().await;
    let found = pulls::get_merge_conflicts(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
        .await
        .unwrap();
    assert_eq!(found.total, 2);
    let paths: Vec<_> = found.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "z.txt"]);
    let a = &found.files[0];
    assert_eq!(a.ancestor.as_deref(), Some("one\ntwo\nthree\n"));
    assert_eq!(a.head.as_deref(), Some("one\nFEATURE\nthree\n"));
    assert_eq!(a.base.as_deref(), Some("one\nMAIN\nthree\n"));
    assert!(
        a.merged.as_deref().is_some_and(|m| m.contains("<<<<<<<")),
        "{:?}",
        a.merged
    );
    assert!(!a.binary && !a.head_deleted);

    // A file without a resolution, or one that does not conflict, is refused; nothing changes.
    let unresolved = pulls::resolve_conflicts(
        w.ctx(),
        &w.alice,
        input(
            &w,
            Some(found.head.clone()),
            vec![choose("a.txt", ResolutionChoice::Head, None)],
        ),
    )
    .await;
    assert_eq!(
        unresolved,
        Err(Error::conflict(pulls::codes::UNRESOLVED_CONFLICTS))
    );
    let stranger = pulls::resolve_conflicts(
        w.ctx(),
        &w.alice,
        input(
            &w,
            Some(found.head.clone()),
            vec![
                choose("a.txt", ResolutionChoice::Head, None),
                choose("z.txt", ResolutionChoice::Base, None),
                choose("README.md", ResolutionChoice::Base, None),
            ],
        ),
    )
    .await;
    assert_eq!(stranger, Err(Error::conflict(pulls::codes::UNRESOLVED_CONFLICTS)));
    // A stale head is refused.
    let stale = pulls::resolve_conflicts(
        w.ctx(),
        &w.alice,
        input(
            &w,
            Some("0".repeat(40)),
            vec![
                choose("a.txt", ResolutionChoice::Head, None),
                choose("z.txt", ResolutionChoice::Base, None),
            ],
        ),
    )
    .await;
    assert_eq!(stale, Err(Error::conflict(pulls::codes::HEAD_CHANGED)));
    assert_eq!(file(&w, "feature", "z.txt").await.as_deref(), Some("feature z\n"));

    // The head's text for one file, edited text for the other.
    let done = pulls::resolve_conflicts(
        w.ctx(),
        &w.alice,
        input(
            &w,
            Some(found.head.clone()),
            vec![
                choose("a.txt", ResolutionChoice::Head, None),
                choose("z.txt", ResolutionChoice::Content, Some("both z\n")),
            ],
        ),
    )
    .await
    .unwrap();
    assert_eq!(done.files, 2);
    assert_eq!(done.old_head, found.head);
    assert_eq!(done.base, found.base);
    assert_eq!(
        file(&w, "feature", "a.txt").await.as_deref(),
        Some("one\nFEATURE\nthree\n")
    );
    assert_eq!(file(&w, "feature", "z.txt").await.as_deref(), Some("both z\n"));
    assert_eq!(
        file(&w, "main", "z.txt").await.as_deref(),
        Some("main z\n"),
        "the base did not move"
    );
    // The pull request merges cleanly now, and the conflicts are gone.
    assert_eq!(w.check(1).await, Mergeability::Mergeable);
    assert_eq!(
        pulls::get_merge_conflicts(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1)).await,
        Err(Error::conflict(pulls::codes::UP_TO_DATE))
    );
}

#[tokio::test]
async fn only_a_writer_resolves_and_a_deleted_file_can_be_taken() {
    let w = World::new().await;
    commit_to(
        w.ctx(),
        &w.alice,
        &w.repo,
        "feature",
        Some("main"),
        vec![put("a.txt", "one\nFEATURE\nthree\n")],
        "Feature edits",
    )
    .await;
    w.open("feature").await;
    crate::code_write::commit_files(
        w.ctx(),
        &w.alice,
        crate::code_write::CommitFiles {
            repo: w.repo.clone(),
            branch: "main".into(),
            create_branch: false,
            start: None,
            expected_tip: None,
            message: "Delete a".into(),
            signoff: false,
            files: vec![crate::code_write::FileOp::Delete {
                path: "a.txt".into(),
                expect: crate::code_write::ExpectedFile::Any,
            }],
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    let found = pulls::get_merge_conflicts(w.ctx(), &w.alice, IssueRef::new(w.repo.clone(), 1))
        .await
        .unwrap();
    assert!(found.files[0].base_deleted, "{:?}", found.files[0]);
    // Somebody who may not write cannot resolve.
    let bob = super::repos::user(w.f.bob, false);
    let refused = pulls::resolve_conflicts(
        w.ctx(),
        &bob,
        input(
            &w,
            Some(found.head.clone()),
            vec![choose("a.txt", ResolutionChoice::Base, None)],
        ),
    )
    .await;
    assert!(
        matches!(refused, Err(Error::Forbidden | Error::NotFound)),
        "{refused:?}"
    );
    // Taking the base's side deletes the file.
    pulls::resolve_conflicts(
        w.ctx(),
        &w.alice,
        input(
            &w,
            Some(found.head),
            vec![choose("a.txt", ResolutionChoice::Base, None)],
        ),
    )
    .await
    .unwrap();
    assert_eq!(file(&w, "feature", "a.txt").await, None);
}
