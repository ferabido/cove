//! E17.10 through a real server: the template button and the generation form.

use cove_core::Actor;
use cove_core::code_write::{self, CommitFiles, ExpectedFile, FileData, FileOp};
use cove_core::repos::{self, CreateRepository, RepoRef, UpdateRepositoryFeatures, Visibility};
use cove_core::users::{self, CreateUser, Password};
use cove_test::TestServer;

const PASSWORD: &str = "a long setup passphrase";

#[tokio::test]
async fn a_template_offers_its_button_and_generates_a_repository() {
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
    let created = users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.com".into(),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let alice = users::user_actor(ctx, &Actor::System, created.id.into())
        .await
        .unwrap();
    let repo = repos::create_repository(
        ctx,
        &alice,
        CreateRepository {
            name: "tpl".into(),
            visibility: Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    code_write::commit_files(
        ctx,
        &alice,
        CommitFiles {
            repo: RepoRef::Id(repo.id),
            branch: "main".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: ["README.md", ".gitea/template"]
                .into_iter()
                .map(|p| FileOp::Write {
                    path: p.into(),
                    content: FileData::Text(
                        if p == "README.md" {
                            "# $REPO_NAME\n"
                        } else {
                            "README.md\n"
                        }
                        .into(),
                    ),
                    mode: None,
                    expect: ExpectedFile::Any,
                })
                .collect(),
            message: "tpl".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    let client = server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "alice"), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    client.get("/alice/tpl/generate").await.assert_status(404);
    repos::update_repository_features(
        ctx,
        &alice,
        RepoRef::Id(repo.id),
        UpdateRepositoryFeatures {
            is_template: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    client
        .get_page("/alice/tpl")
        .await
        .assert_exists("#template-button");
    client
        .get_page("/alice/tpl/generate")
        .await
        .assert_exists("#generate-form");
    let done = client
        .submit_form(
            "/alice/tpl/generate",
            "/alice/tpl/generate",
            &[
                ("owner", "alice"),
                ("name", "fresh"),
                ("visibility", "public"),
                ("git_content", "1"),
            ],
        )
        .await;
    done.assert_status(303);
    assert_eq!(done.header("location"), Some("/alice/fresh"));
    let raw = client.get("/alice/fresh/raw/branch/main/README.md").await;
    assert_eq!(raw.text(), "# fresh\n");
    // A taken name shows the error on the form.
    client
        .submit_form(
            "/alice/tpl/generate",
            "/alice/tpl/generate",
            &[("owner", "alice"), ("name", "fresh"), ("git_content", "1")],
        )
        .await
        .assert_status(422);
}
