//! Import of a Gitea instance (E18.9): a hand-written Gitea SQLite database and data directory with one
//! repository (built by a second server), imported by the admin service.

use std::path::Path;

use cove_core::Actor;
use cove_core::migrate::gitea_import::{ImportGiteaInstance, import_gitea_instance};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, Credentials, Password, UserRef};
use cove_test::TestServer;

const SCHEMA: &str = r#"
CREATE TABLE "user" (id INTEGER PRIMARY KEY, name TEXT, full_name TEXT, email TEXT, passwd TEXT,
  passwd_hash_algo TEXT, salt TEXT, is_admin INTEGER, type INTEGER, is_active INTEGER, created_unix INTEGER);
CREATE TABLE repository (id INTEGER PRIMARY KEY, owner_id INTEGER, name TEXT, description TEXT,
  is_private INTEGER, is_empty INTEGER, is_fork INTEGER, default_branch TEXT);
CREATE TABLE issue (id INTEGER PRIMARY KEY, repo_id INTEGER, "index" INTEGER, poster_id INTEGER, name TEXT,
  content TEXT, milestone_id INTEGER, is_closed INTEGER, is_pull INTEGER, created_unix INTEGER,
  updated_unix INTEGER, closed_unix INTEGER);
CREATE TABLE comment (id INTEGER PRIMARY KEY, type INTEGER, issue_id INTEGER, poster_id INTEGER, content TEXT,
  created_unix INTEGER, updated_unix INTEGER);
CREATE TABLE label (id INTEGER PRIMARY KEY, repo_id INTEGER, name TEXT, color TEXT, description TEXT);
CREATE TABLE issue_label (id INTEGER PRIMARY KEY, issue_id INTEGER, label_id INTEGER);
CREATE TABLE milestone (id INTEGER PRIMARY KEY, repo_id INTEGER, name TEXT, content TEXT, is_closed INTEGER,
  deadline_unix INTEGER, closed_date_unix INTEGER, created_unix INTEGER);
CREATE TABLE issue_assignees (id INTEGER PRIMARY KEY, issue_id INTEGER, assignee_id INTEGER);
CREATE TABLE pull_request (id INTEGER PRIMARY KEY, issue_id INTEGER, head_branch TEXT, base_branch TEXT,
  has_merged INTEGER, merged_commit_id TEXT, merger_id INTEGER, merged_unix INTEGER);
CREATE TABLE "release" (id INTEGER PRIMARY KEY, repo_id INTEGER, publisher_id INTEGER, tag_name TEXT,
  target TEXT, title TEXT, note TEXT, is_draft INTEGER, is_prerelease INTEGER, created_unix INTEGER);
CREATE TABLE attachment (id INTEGER PRIMARY KEY, uuid TEXT, release_id INTEGER, name TEXT, size INTEGER);
CREATE TABLE star (id INTEGER PRIMARY KEY, uid INTEGER, repo_id INTEGER);
CREATE TABLE team (id INTEGER PRIMARY KEY, org_id INTEGER, lower_name TEXT);
CREATE TABLE team_user (id INTEGER PRIMARY KEY, org_id INTEGER, team_id INTEGER, uid INTEGER);

INSERT INTO "user" VALUES
 (1, 'alice', 'Alice A', 'alice@example.org', '501f2341843d06f57a84b5c839064343446f2d4aab5207d5a4dc80a0f25c6f23925f5496e688101247ab2943d3639d21fb2e',
  'pbkdf2$50000$50', 'abcsalt', 1, 0, 1, 1600000000),
 (2, 'bob', 'Bob B', 'bob@example.org', 'deadbeef', 'bcrypt', 'x', 0, 0, 1, 1600000100),
 (3, 'acme', 'Acme Inc', 'acme@example.org', '', '', '', 0, 1, 1, 1600000200);
INSERT INTO repository VALUES (1, 1, 'proj', 'The project', 0, 0, 0, 'trunk'), (2, 3, 'missing', '', 1, 0, 0, 'main');
INSERT INTO milestone VALUES (1, 1, 'v1', 'first', 0, 1700000000, 0, 1600000300);
INSERT INTO label VALUES (1, 1, 'bug', 'ee0701', 'broken');
INSERT INTO issue VALUES
 (10, 1, 1, 2, 'First issue', 'it breaks', 1, 0, 0, 1600001000, 1600001500, 0),
 (11, 1, 2, 1, 'Second issue', 'closed one', 0, 1, 0, 1600002000, 1600002500, 1600002500),
 (12, 1, 3, 2, 'A pull', 'please merge', 0, 1, 1, 1600003000, 1600003500, 1600003500);
INSERT INTO issue_label VALUES (1, 10, 1);
INSERT INTO issue_assignees VALUES (1, 10, 1);
INSERT INTO pull_request VALUES (1, 12, 'topic', 'trunk', 1, 'abc', 1, 1600003500);
INSERT INTO comment VALUES (1, 0, 10, 1, 'looking', 1600001100, 1600001100), (2, 0, 10, 2, 'thanks', 1600001200, 1600001200),
 (3, 1, 10, 1, 'closed (event, not a comment)', 1600001300, 1600001300), (4, 0, 12, 1, 'merged', 1600003400, 1600003400);
INSERT INTO "release" VALUES (1, 1, 1, 'v1.0', 'trunk', 'One', 'notes', 0, 0, 1600004000);
INSERT INTO attachment VALUES (1, 'aabbccdd-0000-4000-8000-000000000001', 1, 'tool.bin', 5);
INSERT INTO star VALUES (1, 2, 1);
INSERT INTO team VALUES (1, 3, 'owners');
INSERT INTO team_user VALUES (1, 3, 1, 1);
"#;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dst = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dst);
        } else {
            std::fs::copy(e.path(), dst).unwrap();
        }
    }
}

/// A Gitea data directory: the database, `gitea-repositories/alice/proj.git` and one attachment.
async fn gitea_dir() -> tempfile::TempDir {
    use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
    let maker = TestServer::start().await;
    users::create_user(
        maker.services(),
        &Actor::System,
        CreateUser {
            name: "maker".into(),
            email: "m@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo = repos::create_repository(
        maker.services(),
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("maker".into())),
            name: "x".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for (create, branch) in [(true, "trunk"), (true, "topic")] {
        code_write::commit_files(
            maker.services(),
            &Actor::System,
            CommitFiles {
                repo: RepoRef::Id(repo.id),
                branch: branch.into(),
                create_branch: create,
                start: None,
                expected_tip: None,
                files: vec![FileOp::Write {
                    path: "f.txt".into(),
                    content: FileData::Text(branch.into()),
                    mode: None,
                    expect: ExpectedFile::Any,
                }],
                message: "m".into(),
                signoff: false,
                allow_empty: false,
            },
        )
        .await
        .unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let src = cove_git::repo_path(maker.data_dir().join("repos"), repo.id.get());
    copy_dir(&src, &dir.path().join("gitea-repositories/alice/proj.git"));
    let att = dir.path().join("attachments/a/a");
    std::fs::create_dir_all(&att).unwrap();
    std::fs::write(att.join("aabbccdd-0000-4000-8000-000000000001"), b"hello").unwrap();
    cove_store::gitea_db::create_from_sql(&dir.path().join("gitea.db"), SCHEMA)
        .await
        .unwrap();
    maker.shutdown().await;
    dir
}

#[tokio::test]
async fn a_gitea_instance_comes_over_and_users_sign_in_with_their_old_passwords() {
    let dir = gitea_dir().await;
    let server = TestServer::start().await;
    let ctx = server.services();
    let input = |dry_run| ImportGiteaInstance {
        data_dir: dir.path().display().to_string(),
        database: None,
        dry_run,
    };

    let dry = import_gitea_instance(ctx, &Actor::System, input(true))
        .await
        .unwrap();
    assert!(dry.dry_run);
    assert_eq!(
        (dry.users_found, dry.organizations_found, dry.repositories_found),
        (2, 1, 2)
    );
    assert_eq!(
        dry.users_created + dry.repositories_created + dry.issues_created,
        0
    );
    assert!(
        dry.notes
            .iter()
            .any(|n| n.contains("bob") && n.contains("not supported"))
    );
    assert!(
        users::get_user(ctx, &Actor::System, UserRef::Name("alice".into()))
            .await
            .is_err(),
        "a dry run writes nothing"
    );

    let report = import_gitea_instance(ctx, &Actor::System, input(false))
        .await
        .unwrap();
    assert_eq!(report.users_created, 2);
    assert_eq!(report.organizations_created, 1);
    assert_eq!(report.repositories_created, 1);
    assert_eq!(report.users_with_password, 1);
    // Counts of the repository that was imported match what the dump holds for it.
    assert_eq!((report.issues_created, report.pulls_created), (2, 1));
    assert_eq!(report.comments_created, 3);
    assert_eq!((report.labels_created, report.milestones_created), (1, 1));
    assert_eq!((report.releases_created, report.assets_created), (1, 1));
    assert_eq!(report.stars_created, 1);
    assert!(
        report.notes.iter().any(|n| n.contains("missing")),
        "{:?}",
        report.notes
    );

    // The old password works, the wrong one does not, and the second sign-in runs on the instance's own hash.
    let ok = |login: &str, pw: &str| Credentials {
        login: login.into(),
        password: Password::new(pw),
    };
    assert!(
        users::authenticate(ctx, &Actor::System, ok("alice", "wrong"))
            .await
            .is_err()
    );
    users::authenticate(ctx, &Actor::System, ok("alice", "oldpass"))
        .await
        .unwrap();
    users::get_user(ctx, &Actor::System, UserRef::Name("alice".into()))
        .await
        .unwrap();
    users::authenticate(ctx, &Actor::System, ok("alice", "oldpass"))
        .await
        .unwrap();
    // A user whose hash is not supported has no password.
    assert!(
        users::authenticate(ctx, &Actor::System, ok("bob", "deadbeef"))
            .await
            .is_err()
    );

    // A second run finds the repository again and changes nothing.
    let again = import_gitea_instance(ctx, &Actor::System, input(false))
        .await
        .unwrap();
    assert_eq!(
        (
            again.users_created,
            again.repositories_created,
            again.issues_created
        ),
        (0, 0, 0)
    );
    assert!(again.notes.iter().any(|n| n.contains("left alone")));

    // Not an administrator.
    assert!(
        import_gitea_instance(ctx, &Actor::Anonymous, input(true))
            .await
            .is_err()
    );
    server.shutdown().await;
}
