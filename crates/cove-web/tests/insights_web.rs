//! E17.8 through a real server: the insights page of a repository with a small history.

use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, Password};
use cove_core::{Actor, insights};
use cove_test::TestServer;

#[tokio::test]
async fn the_insights_page_shows_pending_then_the_computed_numbers() {
    let server = TestServer::start().await;
    let ctx = server.services();
    let admin = CreateUser {
        name: "root".into(),
        email: "root@example.com".into(),
        password: Some(Password::new("a long setup passphrase")),
        ..Default::default()
    };
    users::bootstrap_admin(ctx, &Actor::System, admin).await.unwrap();
    let alice = CreateUser {
        name: "alice".into(),
        email: "alice@example.com".into(),
        ..Default::default()
    };
    let created = users::create_user(ctx, &Actor::System, alice).await.unwrap();
    let alice = users::user_actor(ctx, &Actor::System, created.id.into())
        .await
        .unwrap();
    let repo = repos::create_repository(
        ctx,
        &alice,
        CreateRepository {
            name: "demo".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let client = server.client();
    client
        .get_page("/alice/demo/insights")
        .await
        .assert_exists("#empty");
    code_write::commit_files(
        ctx,
        &alice,
        CommitFiles {
            repo: RepoRef::Id(repo.id),
            branch: "main".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("one\ntwo\n".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "first".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    client
        .get_page("/alice/demo/insights")
        .await
        .assert_exists("#pending");
    insights::compute(ctx, repo.id).await.unwrap();
    let page = client.get_page("/alice/demo/insights").await;
    page.assert_count("#contributors tbody tr", 1);
    page.assert_exists("#commit-frequency svg rect");
    page.assert_count("#commit-graph li", 1);
    assert!(page.text("#commit-graph").contains("first"));
}
