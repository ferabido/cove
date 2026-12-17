//! The package formats (E23.5 to E23.12) at the service level: permissions of the owners, quotas, events and
//! what the formats keep in the shared tables. The protocols are tested over HTTP in `cove-transport`.

use serde_json::json;

use super::repos::{Fixture, user};
use crate::orgs::{self, CreateOrganization, OrgVisibility};
use crate::packages::formats::{cargo, go, npm, pypi};
use crate::packages::{self, PackageType, VersionRef};
use crate::{Actor, Error, codes};

fn npm_doc(name: &str, version: &str, data: &[u8]) -> Vec<u8> {
    use base64ct::{Base64, Encoding};
    json!({
        "name": name,
        "versions": {version: {"name": name, "version": version}},
        "dist-tags": {"latest": version},
        "_attachments": {format!("{name}-{version}.tgz"): {"data": Base64::encode_string(data)}},
    })
    .to_string()
    .into_bytes()
}

#[tokio::test]
async fn formats_check_permissions_quota_and_publish_events() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);

    // Publishing needs the owner; reading follows the visibility.
    let doc = npm_doc("demo", "1.0.0", b"tarball");
    assert_eq!(
        npm::publish(f.ctx(), &Actor::Anonymous, "alice", "demo", &doc).await,
        Err(Error::Unauthenticated)
    );
    assert_eq!(
        npm::publish(f.ctx(), &bob, "alice", "demo", &doc).await,
        Err(Error::Forbidden)
    );
    npm::publish(f.ctx(), &alice, "alice", "demo", &doc)
        .await
        .unwrap();
    assert_eq!(
        npm::publish(f.ctx(), &alice, "alice", "demo", &doc).await,
        Err(Error::conflict(codes::ALREADY_EXISTS))
    );
    let kinds: Vec<_> = f
        .take_events()
        .into_iter()
        .map(|e| e.event.kind())
        .filter(|k| k.starts_with("package."))
        .collect();
    assert_eq!(kinds, ["package.created"]);
    assert!(
        npm::packument(f.ctx(), &Actor::Anonymous, "alice", "demo")
            .await
            .is_ok()
    );
    assert_eq!(
        npm::packument(f.ctx(), &Actor::Anonymous, "alice", "nothing").await,
        Err(Error::NotFound)
    );

    // The quota counts what the formats store; the same bytes again are free.
    let root = user(f.alice, true);
    packages::set_quota(f.ctx(), &root, "alice", 20).await.unwrap();
    npm::publish(
        f.ctx(),
        &alice,
        "alice",
        "demo",
        &npm_doc("demo", "1.0.1", b"tarball"),
    )
    .await
    .unwrap();
    let over = npm::publish(
        f.ctx(),
        &alice,
        "alice",
        "demo",
        &npm_doc("demo", "1.0.2", &[7_u8; 40]),
    )
    .await;
    assert_eq!(over, Err(Error::conflict(codes::QUOTA_EXCEEDED)));
    assert_eq!(
        npm::packument(f.ctx(), &alice, "alice", "demo").await.unwrap()["versions"]
            .as_object()
            .unwrap()
            .len(),
        2
    );

    // The shared service sees format packages: the list, the version, the delete.
    let version = packages::get_version(
        f.ctx(),
        &alice,
        VersionRef::new("alice", PackageType::Npm, "demo", "1.0.0"),
    )
    .await
    .unwrap();
    assert_eq!(version.metadata["name"], "demo");
    assert!(
        packages::install_hint(&version, "https://git.example.com")
            .starts_with("npm install demo --registry=https://git.example.com/")
    );
    packages::delete_version(
        f.ctx(),
        &alice,
        VersionRef::new("alice", PackageType::Npm, "demo", "1.0.0"),
    )
    .await
    .unwrap();
    npm::unpublish(f.ctx(), &alice, "alice", "demo", None)
        .await
        .unwrap();
    assert_eq!(
        npm::packument(f.ctx(), &alice, "alice", "demo").await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn organization_members_publish_through_their_team_role() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);
    orgs::create_organization(
        f.ctx(),
        &alice,
        CreateOrganization {
            name: "acme".into(),
            visibility: OrgVisibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // A private organization is invisible to outsiders, for every format alike.
    assert_eq!(
        go::list(f.ctx(), &bob, "acme", "example.com/m").await,
        Err(Error::NotFound)
    );
    assert_eq!(
        cargo::index(f.ctx(), &bob, "acme", "demo").await,
        Err(Error::NotFound)
    );
    assert_eq!(
        pypi::simple_root(f.ctx(), &Actor::Anonymous, "acme").await,
        Err(Error::NotFound)
    );
    assert_eq!(
        npm::publish(f.ctx(), &bob, "acme", "demo", &npm_doc("demo", "1.0.0", b"x")).await,
        Err(Error::NotFound)
    );
    // The owner of the organization publishes.
    npm::publish(f.ctx(), &alice, "acme", "demo", &npm_doc("demo", "1.0.0", b"x"))
        .await
        .unwrap();
    assert!(npm::packument(f.ctx(), &alice, "acme", "demo").await.is_ok());
}
