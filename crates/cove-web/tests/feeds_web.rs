//! E17.9 through a real server: the feed URLs answer XML for what the viewer may see.

use cove_core::Actor;
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::users::{self, CreateUser, Password};
use cove_test::TestServer;

#[tokio::test]
async fn feeds_answer_xml_and_hide_private_repositories() {
    let server = TestServer::start().await;
    let ctx = server.services();
    users::bootstrap_admin(
        ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            password: Some(Password::new("a long setup passphrase")),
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
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let alice = users::user_actor(ctx, &Actor::System, created.id.into())
        .await
        .unwrap();
    for (name, visibility) in [("demo", Visibility::Public), ("secret", Visibility::Private)] {
        repos::create_repository(
            ctx,
            &alice,
            CreateRepository {
                name: name.into(),
                visibility,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let client = server.client();
    let atom = client.get("/-/feeds/alice.atom").await;
    atom.assert_status(200);
    assert!(
        atom.header("content-type")
            .unwrap()
            .starts_with("application/atom+xml")
    );
    let body = atom.text();
    assert!(body.starts_with("<?xml") && body.contains("<feed xmlns=\"http://www.w3.org/2005/Atom\">"));
    assert!(body.contains("alice/demo") && !body.contains("alice/secret"));
    let rss = client.get("/-/feeds/alice.rss").await;
    assert!(
        rss.header("content-type")
            .unwrap()
            .starts_with("application/rss+xml")
    );
    assert!(rss.text().contains("<rss version=\"2.0\""));
    client.get("/-/feeds/nobody.atom").await.assert_status(404);
    client.get("/-/feeds/alice.txt").await.assert_status(404);
    for kind in ["commits", "releases", "issues"] {
        client
            .get(&format!("/alice/demo/feeds/{kind}.atom"))
            .await
            .assert_status(200);
        client
            .get(&format!("/alice/demo/feeds/{kind}.rss"))
            .await
            .assert_status(200);
        client
            .get(&format!("/alice/secret/feeds/{kind}.atom"))
            .await
            .assert_status(404);
    }
}
