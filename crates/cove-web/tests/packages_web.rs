//! The package pages of E23.1 through a real server: the list of an owner, a version with its files,
//! install instructions and the repository link; a private organization stays hidden.

use cove_core::Actor;
use cove_core::orgs::{self, CreateOrganization, OrgVisibility};
use cove_core::packages::generic::{self, GenericFile};
use cove_core::repos::{self, CreateRepository, RepoRef};
use cove_core::users::{self, CreateUser, Password, UserRef};
use cove_test::TestServer;

const PASSWORD: &str = "a long setup passphrase";

#[tokio::test]
async fn packages_are_listed_and_shown_with_install_instructions() {
    let server = TestServer::start().await;
    let ctx = server.services();
    for name in ["root", "alice"] {
        let input = CreateUser {
            is_admin: name == "root",
            name: name.to_owned(),
            email: format!("{name}@example.com"),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        };
        users::create_user(ctx, &Actor::System, input).await.unwrap();
    }
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "tool".into(),
            visibility: cove_core::repos::Visibility::Public,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for version in ["1.0", "1.1"] {
        generic::upload_bytes(
            ctx,
            &Actor::System,
            GenericFile::new("alice", "tool", version, "tool.bin"),
            None,
            b"bytes",
        )
        .await
        .unwrap();
    }
    cove_core::packages::link_package(
        ctx,
        &Actor::System,
        cove_core::packages::PackageRef::new("alice", cove_core::packages::PackageType::Generic, "tool"),
        Some(RepoRef::Id(repo.id)),
    )
    .await
    .unwrap();

    let anonymous = server.client();
    let list = anonymous.get_page("/alice/-/packages").await;
    list.assert_count("#packages .list li", 1);
    assert!(list.text("#packages").contains("tool"));
    // The latest version is the default.
    let latest = anonymous.get("/alice/-/packages/generic/tool").await;
    latest.assert_status(303);
    let page = anonymous.get_page("/alice/-/packages/generic/tool/1.0").await;
    page.assert_exists("#install");
    page.assert_count("#files .list li", 1);
    assert!(
        page.text("#install")
            .contains("/api/packages/alice/generic/tool/1.0/")
    );
    assert!(page.text("#repository").contains("alice/tool"));
    page.assert_exists("#versions");
    anonymous
        .get("/alice/-/packages/generic/tool/9")
        .await
        .assert_status(404);
    anonymous.get("/nobody/-/packages").await.assert_status(404);

    // A private organization's packages are not found for outsiders.
    orgs::create_organization(
        ctx,
        &Actor::System,
        CreateOrganization {
            name: "acme".into(),
            visibility: OrgVisibility::Private,
            ..Default::default()
        },
    )
    .await
    .ok();
    anonymous.get("/acme/-/packages").await.assert_status(404);
}

#[tokio::test]
async fn a_conan_recipe_shows_its_reference_in_the_install_instruction() {
    let server = TestServer::start().await;
    let ctx = server.services();
    for name in ["root", "alice"] {
        let input = CreateUser {
            is_admin: name == "root",
            name: name.to_owned(),
            email: format!("{name}@example.com"),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        };
        users::create_user(ctx, &Actor::System, input).await.unwrap();
    }
    use cove_core::packages::formats::conan::{self, Reference};
    for (user, channel) in [("_", "_"), ("team", "stable")] {
        let reference = Reference::parse("hello", "1.0", user, channel).unwrap();
        conan::upload(
            ctx,
            &Actor::System,
            "alice",
            &reference,
            "0123456789abcdef",
            None,
            "conanfile.py",
            b"class Hello: pass\n",
        )
        .await
        .unwrap();
    }
    let anonymous = server.client();
    let page = anonymous.get_page("/alice/-/packages/conan/hello/1.0").await;
    let text = page.text("#install");
    assert!(
        text.contains("conan install --requires=hello/1.0 -r alice"),
        "{text}"
    );
    assert!(text.contains("/api/packages/alice/conan"), "{text}");
    let page = anonymous
        .get_page("/alice/-/packages/conan/hello/1.0%40team%40stable")
        .await;
    assert!(
        page.text("#install").contains("--requires=hello/1.0@team/stable"),
        "{}",
        page.text("#install")
    );
}
