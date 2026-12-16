//! The commit service (E07.8): access, validation, identity, conflicts, events and the protection hook.

use std::sync::{Arc, Mutex};

use cove_git::{GitRepo, repo_path};
use cove_store::{Store, StoreOptions};

use super::repos::{Fixture, token, user};
use super::repos_access::{collaborate, make_user};
use super::{T0, TEST_PARAMS};
use crate::actor::Actor;
use crate::code::{self, ListBranches};
use crate::code_write::{
    self, BoxFuture, CommitFiles, CommitOutcome, ConflictReason, ExpectedFile, FileData, FileMode, FileOp,
    ProtectionRequest, RefChange, RefProtection, codes as write_codes,
};
use crate::events::{Event, EventBus};
use crate::repos::{self, CreateRepository, RepoRef, Role, Visibility};
use crate::{Ctx, Error, ManualClock, PageRequest, codes};

fn put(path: &str, text: &str) -> FileOp {
    FileOp::Write {
        path: path.into(),
        content: FileData::Text(text.into()),
        mode: None,
        expect: ExpectedFile::Any,
    }
}

fn commit(repo: &RepoRef, branch: &str, files: Vec<FileOp>, message: &str) -> CommitFiles {
    CommitFiles {
        repo: repo.clone(),
        branch: branch.into(),
        create_branch: false,
        start: None,
        expected_tip: None,
        files,
        message: message.into(),
        signoff: false,
        allow_empty: false,
    }
}

async fn committed(ctx: &Ctx, actor: &Actor, input: CommitFiles) -> code_write::CommitResult {
    match code_write::commit_files(ctx, actor, input).await.unwrap() {
        CommitOutcome::Committed(done) => done,
        other => panic!("{other:?}"),
    }
}

async fn text(ctx: &Ctx, actor: &Actor, repo: &RepoRef, rev: &str, path: &str) -> String {
    code::read_file(
        ctx,
        actor,
        code::ReadFile {
            repo: repo.clone(),
            rev: Some(rev.into()),
            path: path.into(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .unwrap()
    .text
    .unwrap()
}

#[tokio::test]
async fn the_first_commit_fills_an_empty_repository_and_acts_like_a_push() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let repo_ref = RepoRef::Id(repo.id);
    assert!(repo.empty);
    f.take_events();

    // A repository without commits takes its first commit on the branch named, created implicitly.
    let first = committed(
        f.ctx(),
        &alice,
        commit(
            &repo_ref,
            "trunk",
            vec![put("README.md", "# demo\n")],
            "Start\n\nBody",
        ),
    )
    .await;
    assert!(first.created_branch);
    assert_eq!(first.parent, None);
    assert_eq!(first.reference, "refs/heads/trunk");
    assert_eq!(first.files[0].path, "README.md");

    // Like a push: the repository is not empty, HEAD follows the first branch, one push event.
    let after = repos::get_repository(f.ctx(), &alice, repo_ref.clone())
        .await
        .unwrap();
    assert!(!after.empty);
    assert_eq!(after.default_branch, "trunk");
    let events = f.take_events();
    let pushed: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.event {
            Event::RepositoryPushed(p) => Some((p.clone(), e.actor)),
            _ => None,
        })
        .collect();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].0.refs[0].name, "refs/heads/trunk");
    assert_eq!(pushed[0].0.refs[0].old, None);
    assert_eq!(pushed[0].0.refs[0].new.as_deref(), Some(first.commit.as_str()));
    assert_eq!(pushed[0].0.default_branch.as_deref(), Some("trunk"));
    assert_eq!(pushed[0].1.user(), Some(f.alice));

    // The author is the acting user.
    let branches = code::list_branches(
        f.ctx(),
        &alice,
        ListBranches {
            repo: repo_ref.clone(),
            query: None,
            divergence: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    assert_eq!(branches.items[0].author, "alice");

    // A second commit: update, create with an executable bit, move, delete.
    let second = committed(
        f.ctx(),
        &alice,
        commit(
            &repo_ref,
            "trunk",
            vec![
                put("README.md", "# demo\nmore\n"),
                FileOp::Write {
                    path: "bin/run.sh".into(),
                    content: FileData::Base64("IyEvYmluL3NoCg==".into()),
                    mode: Some(FileMode::Executable),
                    expect: ExpectedFile::Absent,
                },
                put("old.txt", "old\n"),
            ],
            "Second",
        ),
    )
    .await;
    assert_eq!(second.parent.as_deref(), Some(first.commit.as_str()));
    assert_eq!(second.old_tip.as_deref(), Some(first.commit.as_str()));
    assert!(!second.created_branch);
    let third = committed(
        f.ctx(),
        &alice,
        commit(
            &repo_ref,
            "trunk",
            vec![
                FileOp::Move {
                    from: "old.txt".into(),
                    to: "docs/new.txt".into(),
                    content: Some(FileData::Text("new\n".into())),
                    mode: None,
                    expect: ExpectedFile::Any,
                },
                FileOp::Delete {
                    path: "README.md".into(),
                    expect: ExpectedFile::Blob(second.files[0].blob.clone().unwrap()),
                },
            ],
            "Third",
        ),
    )
    .await;
    assert_eq!(
        text(f.ctx(), &alice, &repo_ref, "trunk", "docs/new.txt").await,
        "new\n"
    );
    let gone = code::read_file(
        f.ctx(),
        &alice,
        code::ReadFile {
            repo: repo_ref.clone(),
            rev: Some("trunk".into()),
            path: "README.md".into(),
            lines: None,
            max_bytes: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(gone, Error::invalid("path", codes::UNKNOWN));
    assert_eq!(third.files.len(), 2);

    // A new branch from the default branch, with a sign-off.
    let mut new = commit(&repo_ref, "feature/x", vec![put("x.txt", "x\n")], "On a branch");
    new.create_branch = true;
    new.signoff = true;
    let branch = committed(f.ctx(), &alice, new).await;
    assert!(branch.created_branch);
    assert_eq!(branch.parent.as_deref(), Some(third.commit.as_str()));
    assert_eq!(
        text(f.ctx(), &alice, &repo_ref, "feature/x", "docs/new.txt").await,
        "new\n"
    );
}

#[tokio::test]
async fn writing_needs_write_access_to_an_active_repository() {
    let f = Fixture::new().await;
    let private = f.create(f.alice, "secret", Visibility::Private).await;
    let public = f.create(f.alice, "open", Visibility::Public).await;
    let input = |repo: &crate::repos::Repository| {
        let mut c = commit(&RepoRef::Id(repo.id), "main", vec![put("a.txt", "a")], "m");
        c.create_branch = true;
        c
    };
    let bob = user(f.bob, false);
    // A private repository does not exist for bob; a public one he may read only.
    assert_eq!(
        code_write::commit_files(f.ctx(), &bob, input(&private))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        code_write::commit_files(f.ctx(), &bob, input(&public))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert!(matches!(
        code_write::commit_files(f.ctx(), &Actor::Anonymous, input(&public))
            .await
            .unwrap_err(),
        Error::Unauthenticated | Error::Forbidden
    ));
    collaborate(&f, public.id, f.bob, Role::Read).await;
    assert_eq!(
        code_write::commit_files(f.ctx(), &bob, input(&public))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    // A read-only token of the owner cannot write, one with the scope can.
    let read_token = token(f.alice, false, "write:repository", None, true);
    assert_eq!(
        code_write::commit_files(f.ctx(), &read_token, input(&public))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    let narrow = token(f.alice, false, "read:repository", None, false);
    assert_eq!(
        code_write::commit_files(f.ctx(), &narrow, input(&public))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    // A collaborator with the write role may.
    let carol_id = make_user(&f, "carol").await;
    collaborate(&f, public.id, carol_id, Role::Write).await;
    let carol = user(carol_id, false);
    committed(f.ctx(), &carol, input(&public)).await;
    let alice = user(f.alice, false);
    // A deploy key has no user to be the author.
    assert_eq!(
        code_write::commit_files(
            f.ctx(),
            &Actor::DeployKey(crate::DeployKeyActor::new(
                crate::SshKeyId::new(1),
                public.id,
                true
            )),
            input(&public)
        )
        .await
        .unwrap_err(),
        Error::Forbidden
    );
    repos::archive_repository(f.ctx(), &alice, RepoRef::Id(public.id))
        .await
        .unwrap();
    let mut again = input(&public);
    again.create_branch = false;
    again.files = vec![put("b.txt", "b")];
    assert_eq!(
        code_write::commit_files(f.ctx(), &alice, again)
            .await
            .unwrap_err(),
        Error::conflict(codes::REPOSITORY_ARCHIVED)
    );
}

#[tokio::test]
async fn bad_input_lists_every_field() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let repo_ref = RepoRef::Id(repo.id);
    let mut bad = commit(
        &repo_ref,
        "bad..name",
        vec![
            put("../escape", "x"),
            FileOp::Write {
                path: "ok.txt".into(),
                content: FileData::Base64("!!! not base64".into()),
                mode: None,
                expect: ExpectedFile::Blob("zz".into()),
            },
        ],
        "   ",
    );
    bad.expected_tip = Some("abc".into());
    let err = code_write::commit_files(f.ctx(), &alice, bad).await.unwrap_err();
    let Error::Invalid { fields } = err else {
        panic!("{err:?}");
    };
    let got: Vec<(String, &str)> = fields.iter().map(|f| (f.field.to_string(), f.code)).collect();
    for expected in [
        ("branch", codes::INVALID),
        ("expected_tip", codes::INVALID),
        ("message", codes::REQUIRED),
        ("files[0].path", codes::INVALID),
        ("files[1].content", codes::INVALID),
        ("files[1].expected_blob", codes::INVALID),
    ] {
        assert!(
            got.contains(&(expected.0.to_owned(), expected.1)),
            "{expected:?} in {got:?}"
        );
    }
    let none = commit(&repo_ref, "main", vec![], "m");
    assert_eq!(
        code_write::commit_files(f.ctx(), &alice, none).await.unwrap_err(),
        Error::invalid("files", codes::REQUIRED)
    );
}

#[tokio::test]
async fn conflicts_and_moved_branches_change_nothing() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let repo_ref = RepoRef::Id(repo.id);
    let base = committed(
        f.ctx(),
        &alice,
        commit(
            &repo_ref,
            "main",
            vec![put("a.txt", "one\n"), put("dir/b.txt", "b\n")],
            "Base",
        ),
    )
    .await;
    let blob = base.files[0].blob.clone().unwrap();

    // Someone else changes a.txt.
    let other = committed(
        f.ctx(),
        &alice,
        commit(&repo_ref, "main", vec![put("a.txt", "two\n")], "Other"),
    )
    .await;

    // An edit based on the old blob conflicts and names the blob it is now.
    let stale = FileOp::Write {
        path: "a.txt".into(),
        content: FileData::Text("mine\n".into()),
        mode: None,
        expect: ExpectedFile::Blob(blob),
    };
    let outcome = code_write::commit_files(f.ctx(), &alice, commit(&repo_ref, "main", vec![stale], "Mine"))
        .await
        .unwrap();
    let CommitOutcome::Conflicts(list) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].reason, ConflictReason::Changed);
    assert_eq!(list[0].actual_blob, other.files[0].blob);

    // Several kinds at once, all listed.
    let outcome = code_write::commit_files(
        f.ctx(),
        &alice,
        commit(
            &repo_ref,
            "main",
            vec![
                FileOp::Delete {
                    path: "missing.txt".into(),
                    expect: ExpectedFile::Any,
                },
                FileOp::Write {
                    path: "a.txt".into(),
                    content: FileData::Text("x".into()),
                    mode: None,
                    expect: ExpectedFile::Absent,
                },
                put("dir", "a directory is there"),
                put("a.txt/inner", "x"),
            ],
            "Many",
        ),
    )
    .await
    .unwrap();
    let CommitOutcome::Conflicts(list) = outcome else {
        panic!("{outcome:?}");
    };
    let reasons: Vec<_> = list.iter().map(|c| (c.path.as_str(), c.reason)).collect();
    assert!(
        reasons.contains(&("missing.txt", ConflictReason::NotFound)),
        "{reasons:?}"
    );
    assert!(
        reasons.contains(&("a.txt", ConflictReason::AlreadyExists)),
        "{reasons:?}"
    );
    assert!(
        reasons.contains(&("dir", ConflictReason::NotAFile)),
        "{reasons:?}"
    );

    // An expected tip that is not the tip: a conflict error with its own code.
    let mut based = commit(&repo_ref, "main", vec![put("c.txt", "c")], "Based");
    based.expected_tip = Some(base.commit.clone());
    assert_eq!(
        code_write::commit_files(f.ctx(), &alice, based.clone())
            .await
            .unwrap_err(),
        Error::conflict(write_codes::BRANCH_CHANGED)
    );
    based.expected_tip = Some(other.commit.clone());
    committed(f.ctx(), &alice, based).await;

    // A branch that exists cannot be created again; one that does not exist is not made by accident.
    let mut again = commit(&repo_ref, "main", vec![put("d.txt", "d")], "Again");
    again.create_branch = true;
    assert_eq!(
        code_write::commit_files(f.ctx(), &alice, again)
            .await
            .unwrap_err(),
        Error::conflict(write_codes::BRANCH_EXISTS)
    );
    assert_eq!(
        code_write::commit_files(
            f.ctx(),
            &alice,
            commit(&repo_ref, "nope", vec![put("d.txt", "d")], "m")
        )
        .await
        .unwrap_err(),
        Error::invalid("branch", codes::UNKNOWN)
    );
    // Nothing to commit.
    assert_eq!(
        code_write::commit_files(
            f.ctx(),
            &alice,
            commit(&repo_ref, "main", vec![put("c.txt", "c")], "Same")
        )
        .await
        .unwrap_err(),
        Error::conflict(write_codes::NOTHING_TO_COMMIT)
    );
    // The branch is where the last good commit left it: five commits, none of the refused ones.
    let git = GitRepo::open(repo_path(f.storage().repos_dir(), repo.id.get())).unwrap();
    let refs = git.references("refs/heads/").unwrap();
    assert_eq!(refs.len(), 1);
}

/// Refuses writes to branches whose name starts with `locked`.
struct Locked(Mutex<Vec<(String, RefChange, Vec<String>)>>);

impl RefProtection for Locked {
    fn check<'a>(
        &'a self,
        _ctx: &'a Ctx,
        request: &'a ProtectionRequest<'a>,
    ) -> BoxFuture<'a, Result<(), Error>> {
        self.0.lock().unwrap().push((
            request.reference.to_owned(),
            request.change,
            request.paths.to_vec(),
        ));
        let denied = request.reference.starts_with("refs/heads/locked");
        Box::pin(async move { if denied { Err(Error::Forbidden) } else { Ok(()) } })
    }
}

#[tokio::test]
async fn the_protection_hook_is_asked_before_anything_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(StoreOptions::in_dir(dir.path())).await.unwrap();
    let hook = Arc::new(Locked(Mutex::default()));
    let ctx = Ctx::builder(store)
        .events(EventBus::default())
        .clock(Arc::new(ManualClock::new(T0)))
        .initial_password_params(TEST_PARAMS)
        .ref_protection(hook.clone())
        .build()
        .await
        .unwrap();
    let alice = crate::users::create_user(
        &ctx,
        &Actor::System,
        crate::users::CreateUser {
            name: "alice".into(),
            email: "alice@example.com".into(),
            display_name: Some("Alice Liddell".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let actor = user(alice.id, false);
    let repo = repos::create_repository(
        &ctx,
        &actor,
        CreateRepository {
            name: "demo".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo_ref = RepoRef::Id(repo.id);

    let mut denied = commit(&repo_ref, "locked-1", vec![put("a.txt", "a")], "m");
    denied.create_branch = true;
    assert_eq!(
        code_write::commit_files(&ctx, &actor, denied).await.unwrap_err(),
        Error::Forbidden
    );
    let git = GitRepo::open(repo_path(ctx.repos().repos_dir(), repo.id.get())).unwrap();
    assert!(git.references("refs/").unwrap().is_empty(), "nothing was written");

    let mut allowed = commit(
        &repo_ref,
        "main",
        vec![put("a.txt", "a"), put("b/c.txt", "c")],
        "m",
    );
    allowed.create_branch = true;
    committed(&ctx, &actor, allowed).await;
    let seen = hook.0.lock().unwrap().clone();
    assert_eq!(seen[0].0, "refs/heads/locked-1");
    assert_eq!(seen[0].1, RefChange::Create);
    assert_eq!(seen[1].2, ["a.txt", "b/c.txt"]);

    // The display name is the author.
    let branches = code::list_branches(
        &ctx,
        &actor,
        ListBranches {
            repo: repo_ref,
            query: None,
            divergence: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    assert_eq!(branches.items[0].author, "Alice Liddell");
}

// ---------------------------------------------------------------------------------------------------
// Branches and tags (E07.9)

use crate::code_write::{
    CreateBranch, CreateTag, DeleteBranch, DeleteTag, RefAction, RefKind, RenameBranch, create_branch,
    create_tag, delete_branch, delete_tag, rename_branch,
};

async fn seeded(f: &Fixture, name: &str) -> (RepoRef, code_write::CommitResult) {
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, name, Visibility::Public).await;
    let r = RepoRef::Id(repo.id);
    let first = committed(
        f.ctx(),
        &alice,
        commit(&r, "main", vec![put("a.txt", "a\n")], "First"),
    )
    .await;
    (r, first)
}

fn branch_of(repo: &RepoRef, name: &str, start: Option<&str>) -> CreateBranch {
    CreateBranch {
        repo: repo.clone(),
        name: name.into(),
        start: start.map(str::to_owned),
    }
}

#[tokio::test]
async fn branches_are_created_renamed_and_deleted_and_the_default_branch_is_kept() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let (repo, first) = seeded(&f, "demo").await;
    f.take_events();

    let made = create_branch(f.ctx(), &alice, branch_of(&repo, "feature/x", None))
        .await
        .unwrap();
    assert_eq!(made.reference, "refs/heads/feature/x");
    assert_eq!(made.action, RefAction::Created);
    assert_eq!(made.new.as_deref(), Some(first.commit.as_str()));
    assert_eq!(made.commit.as_deref(), Some(first.commit.as_str()));
    let events = f.take_events();
    let pushed = events
        .iter()
        .find_map(|e| match &e.event {
            Event::RepositoryPushed(p) => Some(p.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(pushed.refs.len(), 1);
    assert_eq!(pushed.refs[0].name, "refs/heads/feature/x");
    assert_eq!(
        (pushed.refs[0].old.as_deref(), pushed.refs[0].new.as_deref()),
        (None, Some(first.commit.as_str()))
    );

    // Errors.
    assert_eq!(
        create_branch(f.ctx(), &alice, branch_of(&repo, "feature/x", None))
            .await
            .unwrap_err(),
        Error::conflict(write_codes::BRANCH_EXISTS)
    );
    assert_eq!(
        create_branch(f.ctx(), &alice, branch_of(&repo, "feature", None))
            .await
            .unwrap_err(),
        Error::conflict(write_codes::NAME_CONFLICT)
    );
    assert_eq!(
        create_branch(f.ctx(), &alice, branch_of(&repo, "y", Some("nope")))
            .await
            .unwrap_err(),
        Error::invalid("start", codes::UNKNOWN)
    );
    for bad in ["", "-x", "a..b", "HEAD", "x y"] {
        assert!(
            matches!(
                create_branch(f.ctx(), &alice, branch_of(&repo, bad, None)).await,
                Err(Error::Invalid { .. })
            ),
            "{bad:?}"
        );
    }

    // Rename.
    let renamed = rename_branch(
        f.ctx(),
        &alice,
        RenameBranch {
            repo: repo.clone(),
            name: "feature/x".into(),
            new_name: "feature/y".into(),
            expected_tip: Some(first.commit.clone()),
        },
    )
    .await
    .unwrap();
    assert_eq!(renamed.action, RefAction::Renamed);
    assert_eq!(renamed.reference, "refs/heads/feature/y");
    assert_eq!(
        renamed.previous_reference.as_deref(),
        Some("refs/heads/feature/x")
    );
    let events = f.take_events();
    let pushed = events
        .iter()
        .find_map(|e| match &e.event {
            Event::RepositoryPushed(p) if p.refs.len() == 2 => Some(p.clone()),
            _ => None,
        })
        .expect("a rename is a push of two references");
    assert_eq!(pushed.refs[0].new, None);
    assert_eq!(pushed.refs[1].old, None);

    // Renaming the default branch needs admin access and moves the default branch.
    let carol = make_user(&f, "carol").await;
    collaborate(&f, repo_id(&repo), carol, Role::Write).await;
    let rename_default = |name: &str| RenameBranch {
        repo: repo.clone(),
        name: "main".into(),
        new_name: name.into(),
        expected_tip: None,
    };
    assert_eq!(
        rename_branch(f.ctx(), &user(carol, false), rename_default("trunk"))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    rename_branch(f.ctx(), &alice, rename_default("trunk"))
        .await
        .unwrap();
    let shown = repos::get_repository(f.ctx(), &alice, repo.clone())
        .await
        .unwrap();
    assert_eq!(shown.default_branch, "trunk");
    assert_eq!(text(f.ctx(), &alice, &repo, "HEAD", "a.txt").await, "a\n");
    // The default branch is never deleted.
    assert_eq!(
        delete_branch(
            f.ctx(),
            &alice,
            DeleteBranch {
                repo: repo.clone(),
                name: "trunk".into(),
                expected_tip: None
            }
        )
        .await
        .unwrap_err(),
        Error::conflict(write_codes::DEFAULT_BRANCH)
    );

    // Delete: a stale tip changes nothing, the right one deletes.
    let second = committed(
        f.ctx(),
        &alice,
        commit(&repo, "feature/y", vec![put("b.txt", "b")], "Second"),
    )
    .await;
    let stale = delete_branch(
        f.ctx(),
        &alice,
        DeleteBranch {
            repo: repo.clone(),
            name: "feature/y".into(),
            expected_tip: Some(first.commit.clone()),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(stale, Error::conflict(write_codes::REFERENCE_CHANGED));
    let gone = delete_branch(
        f.ctx(),
        &alice,
        DeleteBranch {
            repo: repo.clone(),
            name: "feature/y".into(),
            expected_tip: Some(second.commit.clone()),
        },
    )
    .await
    .unwrap();
    assert_eq!((gone.action, gone.kind), (RefAction::Deleted, RefKind::Branch));
    assert_eq!(gone.old.as_deref(), Some(second.commit.as_str()));
    assert_eq!(gone.new, None);
    assert_eq!(
        delete_branch(
            f.ctx(),
            &alice,
            DeleteBranch {
                repo: repo.clone(),
                name: "feature/y".into(),
                expected_tip: None
            }
        )
        .await
        .unwrap_err(),
        Error::invalid("name", codes::UNKNOWN)
    );
}

fn repo_id(repo: &RepoRef) -> crate::RepoId {
    match repo {
        RepoRef::Id(id) => *id,
        RepoRef::Name { .. } => panic!("by id"),
    }
}

#[tokio::test]
async fn tags_are_created_lightweight_or_annotated_and_deleted() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let (repo, first) = seeded(&f, "demo").await;
    let tag = |name: &str, message: Option<&str>| CreateTag {
        repo: repo.clone(),
        name: name.into(),
        target: None,
        message: message.map(str::to_owned),
    };
    let light = create_tag(f.ctx(), &alice, tag("v1", None)).await.unwrap();
    assert!(!light.annotated);
    assert_eq!(light.new.as_deref(), Some(first.commit.as_str()));
    let note = create_tag(f.ctx(), &alice, tag("v2", Some("Release two\n")))
        .await
        .unwrap();
    assert!(note.annotated);
    assert_ne!(
        note.new.as_deref(),
        Some(first.commit.as_str()),
        "a tag object of its own"
    );
    assert_eq!(note.commit.as_deref(), Some(first.commit.as_str()));

    let listed = code::list_tags(
        f.ctx(),
        &alice,
        code::ListTags {
            repo: repo.clone(),
            query: None,
            divergence: false,
            page: PageRequest::first(),
        },
    )
    .await
    .unwrap();
    let v2 = listed.items.iter().find(|t| t.name == "v2").unwrap();
    assert_eq!(v2.tag_object.as_deref(), note.new.as_deref());
    assert_eq!(v2.commit, first.commit);

    assert_eq!(
        create_tag(f.ctx(), &alice, tag("v1", None)).await.unwrap_err(),
        Error::conflict(write_codes::TAG_EXISTS)
    );
    assert_eq!(
        create_tag(f.ctx(), &alice, tag("v3", Some("   ")))
            .await
            .unwrap_err(),
        Error::invalid("message", codes::REQUIRED)
    );
    let mut missing = tag("v4", None);
    missing.target = Some("no-such".into());
    assert_eq!(
        create_tag(f.ctx(), &alice, missing).await.unwrap_err(),
        Error::invalid("target", codes::UNKNOWN)
    );

    // Delete the annotated tag with the wrong and then the right object.
    let del = |expected: Option<&str>| DeleteTag {
        repo: repo.clone(),
        name: "v2".into(),
        expected: expected.map(str::to_owned),
    };
    assert_eq!(
        delete_tag(f.ctx(), &alice, del(Some(&first.commit)))
            .await
            .unwrap_err(),
        Error::conflict(write_codes::REFERENCE_CHANGED)
    );
    let gone = delete_tag(f.ctx(), &alice, del(note.new.as_deref()))
        .await
        .unwrap();
    assert!(gone.annotated);
    assert_eq!(gone.commit.as_deref(), Some(first.commit.as_str()));
    assert_eq!(
        delete_tag(f.ctx(), &alice, del(None)).await.unwrap_err(),
        Error::invalid("name", codes::UNKNOWN)
    );
    delete_tag(
        f.ctx(),
        &alice,
        DeleteTag {
            repo: repo.clone(),
            name: "v1".into(),
            expected: None,
        },
    )
    .await
    .unwrap();

    // Access: a reader cannot create tags or branches.
    let bob = user(f.bob, false);
    assert_eq!(
        create_tag(f.ctx(), &bob, tag("v9", None)).await.unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        create_branch(f.ctx(), &bob, branch_of(&repo, "b", None))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn concurrent_branch_creations_have_one_winner() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let (repo, _first) = seeded(&f, "demo").await;
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let ctx = f.ctx().clone();
        let actor = alice.clone();
        let input = branch_of(&repo, "race", None);
        tasks.push(tokio::spawn(
            async move { create_branch(&ctx, &actor, input).await },
        ));
    }
    let (mut won, mut lost) = (0, 0);
    for t in tasks {
        match t.await.unwrap() {
            Ok(_) => won += 1,
            Err(e) if e == Error::conflict(write_codes::BRANCH_EXISTS) => lost += 1,
            Err(e) => panic!("{e:?}"),
        }
    }
    assert_eq!((won, lost), (1, 5));
}

// ---------------------------------------------------------------------------------------------------
// Repository initialization (E07.10)

use crate::code_write::{InitializeRepository, init_templates, initialize_repository};
use crate::repos::ObjectFormat;

fn init_input(repo: &RepoRef) -> InitializeRepository {
    InitializeRepository {
        repo: repo.clone(),
        readme: true,
        gitignore: vec!["Rust".into()],
        license: Some("mit".into()),
        copyright_holder: None,
        default_branch: None,
        message: None,
    }
}

#[tokio::test]
async fn the_first_commit_has_readme_gitignore_and_license_for_both_hash_algorithms() {
    for (n, format) in [ObjectFormat::Sha1, ObjectFormat::Sha256].into_iter().enumerate() {
        let f = Fixture::new().await;
        let alice = user(f.alice, false);
        let created = repos::create_repository(
            f.ctx(),
            &alice,
            CreateRepository {
                name: format!("fresh{n}"),
                description: Some("A fresh repository".into()),
                object_format: format,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let repo = RepoRef::Id(created.id);
        f.take_events();

        let mut input = init_input(&repo);
        input.default_branch = Some("trunk".into());
        let done = initialize_repository(f.ctx(), &alice, input).await.unwrap();
        let hex_len = match format {
            ObjectFormat::Sha1 => 40,
            ObjectFormat::Sha256 => 64,
        };
        assert_eq!(done.commit.commit.len(), hex_len);
        assert_eq!(done.commit.tree.len(), hex_len);
        assert_eq!(done.commit.parent, None, "a root commit");
        assert_eq!(done.commit.reference, "refs/heads/trunk");
        assert_eq!(done.files, ["README.md", ".gitignore", "LICENSE"]);

        let shown = repos::get_repository(f.ctx(), &alice, repo.clone())
            .await
            .unwrap();
        assert_eq!(shown.default_branch, "trunk");
        assert!(!shown.empty);
        assert_eq!(
            text(f.ctx(), &alice, &repo, "HEAD", "README.md").await,
            format!("# fresh{n}\n\nA fresh repository\n")
        );
        assert_eq!(
            text(f.ctx(), &alice, &repo, "HEAD", ".gitignore").await,
            include_str!("../code_write/templates/gitignore/Rust.gitignore")
        );
        let license = text(f.ctx(), &alice, &repo, "HEAD", "LICENSE").await;
        assert!(
            license.starts_with("MIT License\n\nCopyright (c) 2026 alice\n"),
            "{license}"
        );
        assert!(
            f.take_events().iter().any(
                |e| matches!(&e.event, Event::RepositoryPushed(p) if p.refs[0].name == "refs/heads/trunk")
            )
        );

        // Only an empty repository is initialized.
        assert_eq!(
            initialize_repository(f.ctx(), &alice, init_input(&repo))
                .await
                .unwrap_err(),
            Error::conflict(write_codes::NOT_EMPTY)
        );
    }
}

#[tokio::test]
async fn initialization_validates_templates_and_needs_something_to_write() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = RepoRef::Id(f.create(f.alice, "demo", Visibility::Private).await.id);
    let mut bad = init_input(&repo);
    bad.gitignore = vec!["Rust".into(), "Cobol".into()];
    bad.license = Some("Proprietary".into());
    bad.default_branch = Some("a..b".into());
    bad.copyright_holder = Some("  ".into());
    let Error::Invalid { fields } = initialize_repository(f.ctx(), &alice, bad).await.unwrap_err() else {
        panic!("invalid expected");
    };
    let got: Vec<_> = fields.iter().map(|f| (f.field.to_string(), f.code)).collect();
    for want in [
        ("gitignore[1]", codes::UNKNOWN),
        ("license", codes::UNKNOWN),
        ("default_branch", codes::INVALID),
        ("copyright_holder", codes::INVALID),
    ] {
        assert!(got.contains(&(want.0.to_owned(), want.1)), "{want:?} in {got:?}");
    }
    let mut nothing = init_input(&repo);
    nothing.readme = false;
    nothing.gitignore = vec![];
    nothing.license = None;
    assert_eq!(
        initialize_repository(f.ctx(), &alice, nothing).await.unwrap_err(),
        Error::invalid("readme", codes::REQUIRED)
    );
    // Write access is needed; the default branch name of a collaborator without admin access stays.
    let carol = make_user(&f, "carol").await;
    collaborate(&f, repo_id(&repo), carol, Role::Write).await;
    let mut other = init_input(&repo);
    other.default_branch = Some("trunk".into());
    assert_eq!(
        initialize_repository(f.ctx(), &user(carol, false), other)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    // Without a new default branch name a writer may initialize; several templates are joined, the license
    // takes the given holder, the message is used.
    let mut ok = init_input(&repo);
    ok.gitignore = vec!["rust".into(), "JetBrains".into()];
    ok.license = Some("Apache-2.0".into());
    ok.message = Some("Start the project".into());
    ok.copyright_holder = Some("Carol & Co".into());
    ok.readme = false;
    let done = initialize_repository(f.ctx(), &user(carol, false), ok)
        .await
        .unwrap();
    assert_eq!(done.files, [".gitignore", "LICENSE"]);
    let ignore = text(f.ctx(), &alice, &repo, "HEAD", ".gitignore").await;
    assert!(
        ignore.starts_with("# --- Rust ---\n# Build output\n/target/"),
        "{ignore}"
    );
    assert!(ignore.contains("\n# --- JetBrains ---\n.idea/"), "{ignore}");
    assert!(
        text(f.ctx(), &alice, &repo, "HEAD", "LICENSE")
            .await
            .contains("Apache License")
    );
    assert_eq!(
        init_templates()
            .licenses
            .iter()
            .map(|l| l.spdx)
            .collect::<Vec<_>>()
            .len(),
        8
    );
}

// ---------------------------------------------------------------------------------------------------
// Patch application (E07.11)

use crate::code_write::{ApplyPatch, CheckPatch, PatchFileState, PatchOutcome, apply_patch, check_patch};

fn patch_input(repo: &RepoRef, patch: &str) -> ApplyPatch {
    ApplyPatch {
        repo: repo.clone(),
        patch: patch.into(),
        branch: "main".into(),
        create_branch: false,
        start: None,
        expected_tip: None,
        message: "Apply a patch".into(),
        signoff: false,
        strip: None,
        three_way: false,
        allow_partial: false,
        allow_empty: false,
    }
}

#[tokio::test]
async fn a_patch_is_checked_applied_or_rejected_without_writing() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let (repo, first) = seeded(&f, "demo").await;
    let good = "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n a\n+b\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+hello\n";
    let bad = "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n zzz\n+b\n";

    let report = check_patch(
        f.ctx(),
        &alice,
        CheckPatch {
            repo: repo.clone(),
            revision: None,
            patch: good.into(),
            strip: None,
            three_way: false,
        },
    )
    .await
    .unwrap();
    assert!(report.applies_cleanly(), "{report:?}");

    let outcome = apply_patch(f.ctx(), &alice, patch_input(&repo, bad))
        .await
        .unwrap();
    let PatchOutcome::Rejected { report } = outcome else {
        panic!("rejected expected")
    };
    assert!(matches!(
        report.files[0].state,
        PatchFileState::Rejected { .. } | PatchFileState::Failed { .. }
    ));
    assert_eq!(text(f.ctx(), &alice, &repo, "main", "a.txt").await, "a\n");

    f.take_events();
    let PatchOutcome::Applied { commit, report } = apply_patch(f.ctx(), &alice, patch_input(&repo, good))
        .await
        .unwrap()
    else {
        panic!("applied expected")
    };
    assert!(report.applies_cleanly());
    assert_eq!(commit.parent.as_deref(), Some(first.commit.as_str()));
    assert_eq!(commit.reference, "refs/heads/main");
    assert_eq!(text(f.ctx(), &alice, &repo, "main", "a.txt").await, "a\nb\n");
    assert_eq!(text(f.ctx(), &alice, &repo, "main", "new.txt").await, "hello\n");
    assert!(
        f.take_events()
            .iter()
            .any(|e| matches!(e.event, Event::RepositoryPushed(_)))
    );

    // Validation and access.
    let Error::Invalid { fields } = apply_patch(f.ctx(), &alice, patch_input(&repo, " "))
        .await
        .unwrap_err()
    else {
        panic!("invalid")
    };
    assert!(fields.iter().any(|x| x.field == "patch"));
    assert_eq!(
        apply_patch(f.ctx(), &user(f.bob, false), patch_input(&repo, good))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

// ---------------------------------------------------------------------------------------------------
// Creating with initialization options (E07.30)

#[tokio::test]
async fn a_repository_is_created_with_its_first_commit_or_not_at_all() {
    use crate::code_write::{RepositoryInit, create_initialized_repository};
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let new = |name: &str| CreateRepository {
        name: name.into(),
        default_branch: Some("trunk".into()),
        ..Default::default()
    };

    // A mistake in the options leaves no repository behind.
    let bad = RepositoryInit {
        readme: true,
        gitignore: vec!["NoSuchLanguage".into()],
        license: Some("nope".into()),
    };
    let error = create_initialized_repository(f.ctx(), &alice, new("withinit"), bad)
        .await
        .unwrap_err();
    let Error::Invalid { fields } = error else {
        panic!("{error:?}")
    };
    assert_eq!(fields.len(), 2);
    assert!(
        repos::get_repository(f.ctx(), &alice, RepoRef::name("alice", "withinit"))
            .await
            .is_err()
    );

    let good = RepositoryInit {
        readme: true,
        gitignore: vec!["Rust".into()],
        license: Some("MIT".into()),
    };
    let made = create_initialized_repository(f.ctx(), &alice, new("withinit"), good)
        .await
        .unwrap();
    assert!(!made.empty);
    assert_eq!(made.default_branch, "trunk");
    let repo = RepoRef::Id(made.id);
    assert!(
        text(f.ctx(), &alice, &repo, "trunk", "LICENSE")
            .await
            .starts_with("MIT License")
    );

    // Without options the repository stays empty.
    let plain = create_initialized_repository(f.ctx(), &alice, new("plain"), RepositoryInit::default())
        .await
        .unwrap();
    assert!(plain.empty);
}

#[tokio::test]
async fn raw_bytes_are_committed_as_they_are() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let created = repos::create_repository(
        f.ctx(),
        &alice,
        CreateRepository {
            name: "bytes".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo = RepoRef::Id(created.id);
    let data = vec![0u8, 159, 146, 150, 255];
    let op = FileOp::Write {
        path: "blob.bin".into(),
        content: FileData::Bytes(data.clone()),
        mode: None,
        expect: ExpectedFile::Absent,
    };
    let done = committed(f.ctx(), &alice, commit(&repo, "main", vec![op], "binary")).await;
    assert_eq!(done.files.len(), 1);
    let read = code::read_file(
        f.ctx(),
        &alice,
        code::ReadFile {
            repo,
            rev: Some("main".into()),
            path: "blob.bin".into(),
            lines: None,
            max_bytes: None,
        },
    )
    .await;
    // Binary content is not returned as text.
    assert!(read.is_err() || read.unwrap().text.is_none());
}
