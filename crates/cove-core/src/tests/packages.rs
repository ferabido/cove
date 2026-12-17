//! Packages (E23.1 to E23.3): permissions, deduplication, quotas, cleanup rules, generic files and the
//! container registry functions.

use futures_core::Stream;

use super::repos::{Fixture, user};
use super::repos_access::make_user;
use crate::events::Event;
use crate::orgs::{self, CreateOrganization, OrgVisibility};
use crate::packages::container::{self, ContainerError, ImageRef, Started};
use crate::packages::generic::{self, GenericFile};
use crate::packages::{self, CleanupRule, ListPackages, ListVersions, PackageRef, PackageType, VersionRef};
use crate::teams::{self, CreateTeam, Role, TeamMemberInput};
use crate::{Actor, Error, PageRequest, codes};

fn file(owner: &str, package: &str, version: &str, name: &str) -> GenericFile {
    GenericFile::new(owner, package, version, name)
}

async fn put(f: &Fixture, actor: &Actor, owner: &str, version: &str, name: &str, content: &[u8]) {
    generic::upload_bytes(f.ctx(), actor, file(owner, "tool", version, name), None, content)
        .await
        .unwrap();
}

async fn read_all(download: packages::FileDownload) -> Vec<u8> {
    let mut stream = Box::pin(download.into_stream());
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        out.extend(chunk.unwrap());
    }
    out
}

fn object_count(f: &Fixture) -> usize {
    let dir = f.ctx().data_dir().join("attachments");
    let mut n = 0;
    for shard in std::fs::read_dir(dir).unwrap().flatten() {
        if shard.file_name().len() == 2 {
            n += std::fs::read_dir(shard.path()).unwrap().count();
        }
    }
    n
}

async fn org(f: &Fixture, visibility: OrgVisibility) {
    let input = CreateOrganization {
        name: "acme".to_owned(),
        visibility,
        ..Default::default()
    };
    orgs::create_organization(f.ctx(), &user(f.alice, false), input)
        .await
        .unwrap();
}

#[tokio::test]
async fn generic_round_trip_events_and_deduplication() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    put(&f, &alice, "alice", "1.0", "a.bin", b"same").await;
    put(&f, &alice, "alice", "1.0", "b.bin", b"same").await;
    put(&f, &alice, "alice", "1.1", "a.bin", b"other").await;
    // Two files, one object; the object is shared by name-independent content.
    assert_eq!(object_count(&f), 2);
    let kinds: Vec<_> = f
        .take_events()
        .into_iter()
        .map(|e| e.event.kind())
        .filter(|k| k.starts_with("package."))
        .collect();
    assert_eq!(kinds, ["package.created", "package.created"]);

    let download = generic::download(f.ctx(), &Actor::Anonymous, file("alice", "tool", "1.0", "a.bin"))
        .await
        .unwrap();
    assert_eq!(download.file.size, 4);
    assert_eq!(read_all(download).await, b"same");
    let version = packages::get_version(
        f.ctx(),
        &Actor::Anonymous,
        VersionRef::new("alice", PackageType::Generic, "tool", "1.0"),
    )
    .await
    .unwrap();
    assert_eq!((version.download_count, version.size), (1, 8));
    let files = packages::list_files(
        f.ctx(),
        &alice,
        VersionRef::new("alice", PackageType::Generic, "TOOL", "1.0"),
    )
    .await
    .unwrap();
    assert_eq!(
        files.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
        ["a.bin", "b.bin"]
    );
    assert_eq!(files[0].sha256.len(), 64);
    assert_eq!(files[0].md5.len(), 32);

    // The same file name again is a conflict; a bad name is invalid.
    let again =
        generic::upload_bytes(f.ctx(), &alice, file("alice", "tool", "1.0", "a.bin"), None, b"x").await;
    assert_eq!(again, Err(Error::conflict(codes::ALREADY_EXISTS)));
    let bad = generic::upload_bytes(
        f.ctx(),
        &alice,
        file("alice", "to ol", "1.0", "a.bin"),
        None,
        b"x",
    )
    .await;
    assert!(matches!(bad, Err(Error::Invalid { .. })), "{bad:?}");

    // The last file takes the version with it.
    generic::delete_file(f.ctx(), &alice, file("alice", "tool", "1.1", "a.bin"))
        .await
        .unwrap();
    let gone = packages::get_version(
        f.ctx(),
        &alice,
        VersionRef::new("alice", PackageType::Generic, "tool", "1.1"),
    )
    .await;
    assert_eq!(gone, Err(Error::NotFound));
    let kinds: Vec<_> = f.take_events().into_iter().map(|e| e.event.kind()).collect();
    assert!(kinds.contains(&"package.deleted"), "{kinds:?}");

    let page = packages::list_packages(
        f.ctx(),
        &Actor::Anonymous,
        ListPackages {
            owner: "alice".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].version_count, 1);
    assert_eq!(page.items[0].latest_version.as_deref(), Some("1.0"));
}

#[tokio::test]
async fn permissions_for_users_and_organizations() {
    let f = Fixture::new().await;
    let (alice, bob, root) = (user(f.alice, false), user(f.bob, false), user(f.admin, true));
    put(&f, &alice, "alice", "1", "a.bin", b"x").await;

    // Readable by everyone for a public owner, writable by the owner and administrators only.
    assert!(
        generic::download(f.ctx(), &bob, file("alice", "tool", "1", "a.bin"))
            .await
            .is_ok()
    );
    let denied = generic::upload_bytes(f.ctx(), &bob, file("alice", "tool", "2", "a.bin"), None, b"x").await;
    assert_eq!(denied.unwrap_err(), Error::Forbidden);
    let anonymous = generic::upload_bytes(
        f.ctx(),
        &Actor::Anonymous,
        file("alice", "tool", "2", "a.bin"),
        None,
        b"x",
    )
    .await;
    assert_eq!(anonymous.unwrap_err(), Error::Unauthenticated);
    assert!(
        generic::upload_bytes(f.ctx(), &root, file("alice", "tool", "2", "a.bin"), None, b"x")
            .await
            .is_ok()
    );
    assert_eq!(
        packages::delete_version(
            f.ctx(),
            &bob,
            VersionRef::new("alice", PackageType::Generic, "tool", "1")
        )
        .await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        packages::get_version(
            f.ctx(),
            &bob,
            VersionRef::new("nobody", PackageType::Generic, "tool", "1")
        )
        .await,
        Err(Error::NotFound)
    );

    // A private organization is invisible to outsiders; its members read, writers write.
    org(&f, OrgVisibility::Private).await;
    let carol = make_user(&f, "carol").await;
    let dave = make_user(&f, "dave").await;
    for (team, role, member) in [("readers", Role::Read, carol), ("writers", Role::Write, dave)] {
        let id = teams::create_team(f.ctx(), &alice, CreateTeam::new("acme", team, role))
            .await
            .unwrap()
            .id;
        teams::add_team_member(
            f.ctx(),
            &alice,
            TeamMemberInput {
                team: id.into(),
                user: member.into(),
            },
        )
        .await
        .unwrap();
    }
    put(&f, &alice, "acme", "1", "a.bin", b"org").await;
    assert_eq!(
        generic::download(f.ctx(), &bob, file("acme", "tool", "1", "a.bin"))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        generic::download(f.ctx(), &Actor::Anonymous, file("acme", "tool", "1", "a.bin"))
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let carol = user(carol, false);
    let dave = user(dave, false);
    assert!(
        generic::download(f.ctx(), &carol, file("acme", "tool", "1", "a.bin"))
            .await
            .is_ok()
    );
    assert_eq!(
        generic::upload_bytes(f.ctx(), &carol, file("acme", "tool", "2", "a.bin"), None, b"x")
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    put(&f, &dave, "acme", "2", "a.bin", b"by writer").await;
}

#[tokio::test]
async fn quotas_count_distinct_blobs_and_are_set_by_administrators() {
    let f = Fixture::new().await;
    let (alice, root) = (user(f.alice, false), user(f.admin, true));
    assert_eq!(
        packages::set_quota(f.ctx(), &alice, "alice", 10)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    packages::set_quota(f.ctx(), &root, "alice", 10).await.unwrap();
    put(&f, &alice, "alice", "1", "a.bin", b"123456").await;
    // The same content costs nothing again; other content that crosses the quota is refused.
    put(&f, &alice, "alice", "2", "a.bin", b"123456").await;
    let over = generic::upload_bytes(
        f.ctx(),
        &alice,
        file("alice", "tool", "3", "a.bin"),
        None,
        b"abcdefgh",
    )
    .await;
    assert_eq!(over.unwrap_err(), Error::conflict(codes::QUOTA_EXCEEDED));
    let usage = packages::get_usage(f.ctx(), &alice, "alice").await.unwrap();
    assert_eq!((usage.used, usage.quota), (6, 10));
    // Nothing of the refused upload stayed.
    assert_eq!(object_count(&f), 1);
}

#[tokio::test]
async fn cleanup_rules_and_unused_blobs() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    for (n, version) in ["1.0", "1.1", "1.2", "2.0-rc1"].into_iter().enumerate() {
        put(
            &f,
            &alice,
            "alice",
            version,
            "a.bin",
            format!("content {n}").as_bytes(),
        )
        .await;
    }
    let rule = CleanupRule {
        package_type: "generic".into(),
        enabled: true,
        keep_count: 1,
        keep_pattern: "1.0".into(),
        remove_days: 0,
        remove_pattern: "1.*".into(),
        match_full_name: false,
    };
    packages::set_cleanup_rule(f.ctx(), &alice, "alice", rule)
        .await
        .unwrap();
    assert_eq!(
        packages::list_cleanup_rules(f.ctx(), &alice, "alice")
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        packages::cleanup_packages(f.ctx(), &alice).await.unwrap_err(),
        Error::Forbidden
    );
    let report = crate::packages::cleanup_for_tests(f.ctx()).await;
    // Newest is 2.0-rc1 (kept by count); 1.0 is kept by pattern; 1.1 and 1.2 match the removal glob.
    assert_eq!(report.versions, 2, "{report:?}");
    let left = packages::list_versions(
        f.ctx(),
        &alice,
        ListVersions {
            owner: "alice".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut names: Vec<_> = left.items.iter().map(|v| v.version.clone()).collect();
    names.sort();
    assert_eq!(names, ["1.0", "2.0-rc1"]);
    // Their blobs and objects went with the cleanup.
    assert_eq!(report.blobs, 2);
    assert_eq!(object_count(&f), 2);
    packages::delete_cleanup_rule(f.ctx(), &alice, "alice", PackageType::Generic)
        .await
        .unwrap();
    assert_eq!(
        packages::delete_cleanup_rule(f.ctx(), &alice, "alice", PackageType::Generic).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn deleting_a_package_and_linking_it_to_a_repository() {
    let f = Fixture::new().await;
    let alice = user(f.alice, false);
    let repo = f.create(f.alice, "tool", crate::repos::Visibility::Public).await;
    put(&f, &alice, "alice", "1", "a.bin", b"x").await;
    put(&f, &alice, "alice", "2", "a.bin", b"y").await;
    let linked = packages::link_package(
        f.ctx(),
        &alice,
        PackageRef::new("alice", PackageType::Generic, "tool"),
        Some(crate::repos::RepoRef::Id(repo.id)),
    )
    .await
    .unwrap();
    assert_eq!(linked.repository, Some(repo.id));
    // Another owner's repository cannot be linked.
    let other = f.create(f.bob, "other", crate::repos::Visibility::Public).await;
    let refused = packages::link_package(
        f.ctx(),
        &alice,
        PackageRef::new("alice", PackageType::Generic, "tool"),
        Some(crate::repos::RepoRef::Id(other.id)),
    )
    .await;
    assert!(refused.is_err());
    f.take_events();
    packages::delete_package(
        f.ctx(),
        &alice,
        PackageRef::new("alice", PackageType::Generic, "tool"),
    )
    .await
    .unwrap();
    let deleted = f
        .take_events()
        .into_iter()
        .filter(|e| matches!(e.event, Event::PackageDeleted(_)))
        .count();
    assert_eq!(deleted, 2);
    let page = packages::list_packages(
        f.ctx(),
        &alice,
        ListPackages {
            owner: "alice".into(),
            page: PageRequest::first(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(page.items.is_empty());
}

fn digest_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!(
        "sha256:{}",
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

async fn push_blob(f: &Fixture, actor: &Actor, image: &ImageRef, content: &[u8]) -> String {
    let Started::Session(session) = container::start_upload(f.ctx(), actor, image, None)
        .await
        .unwrap()
    else {
        panic!("a session")
    };
    let mut half = container::open_upload(f.ctx(), actor, image, &session.uuid, Some(0))
        .await
        .unwrap();
    half.write(&content[..content.len() / 2]).await.unwrap();
    let paused = half.pause().await.unwrap();
    assert_eq!(paused.size, (content.len() / 2) as u64);
    // A chunk at the wrong offset is refused.
    let wrong = container::open_upload(f.ctx(), actor, image, &session.uuid, Some(0)).await;
    assert!(matches!(wrong, Err(ContainerError::RangeInvalid { .. })));
    let mut rest = container::open_upload(f.ctx(), actor, image, &session.uuid, Some(paused.size))
        .await
        .unwrap();
    rest.write(&content[content.len() / 2..]).await.unwrap();
    let digest = digest_of(content);
    let info = rest.finish(&digest).await.unwrap();
    assert_eq!(info.digest, digest);
    digest
}

fn image_manifest(config: &str, layers: &[(&str, usize)]) -> Vec<u8> {
    let layers: Vec<_> = layers
        .iter()
        .map(|(d, s)| serde_json::json!({"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": d, "size": s}))
        .collect();
    serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": config, "size": 2},
        "layers": layers,
    }))
    .unwrap()
}

#[tokio::test]
async fn container_images_blobs_manifests_tags_and_garbage_collection() {
    let f = Fixture::new().await;
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let image = ImageRef::parse("alice/app").unwrap();
    let config = push_blob(&f, &alice, &image, b"{}").await;
    let layer = push_blob(&f, &alice, &image, b"layer bytes of the image").await;
    assert_eq!(
        container::blob_stat(f.ctx(), &Actor::Anonymous, &image, &layer)
            .await
            .unwrap()
            .size,
        24
    );

    // A manifest that names a missing blob is refused; a good one makes a tag.
    let missing = image_manifest(&config, &[(&digest_of(b"nope"), 4)]);
    assert_eq!(
        container::put_manifest(f.ctx(), &alice, &image, "v1", None, &missing)
            .await
            .unwrap_err(),
        ContainerError::ManifestBlobUnknown
    );
    let manifest = image_manifest(&config, &[(&layer, 24)]);
    let pushed = container::put_manifest(f.ctx(), &alice, &image, "v1", None, &manifest)
        .await
        .unwrap();
    assert_eq!(pushed.digest, digest_of(&manifest));
    // By digest the content must match.
    assert_eq!(
        container::put_manifest(f.ctx(), &alice, &image, &digest_of(b"x"), None, &manifest)
            .await
            .unwrap_err(),
        ContainerError::DigestInvalid
    );
    container::put_manifest(f.ctx(), &alice, &image, "latest", None, &manifest)
        .await
        .unwrap();

    let by_tag = container::get_manifest(f.ctx(), &Actor::Anonymous, &image, "v1")
        .await
        .unwrap();
    let by_digest = container::get_manifest(f.ctx(), &Actor::Anonymous, &image, &pushed.digest)
        .await
        .unwrap();
    assert_eq!(by_tag, by_digest);
    assert_eq!(by_tag.content, manifest);
    assert_eq!(by_tag.media_type, "application/vnd.oci.image.manifest.v1+json");
    let tags = container::list_tags(f.ctx(), &Actor::Anonymous, &image, Some(1), None)
        .await
        .unwrap();
    assert_eq!((tags.tags.clone(), tags.more), (vec!["latest".to_owned()], true));
    let tags = container::list_tags(f.ctx(), &Actor::Anonymous, &image, None, Some("latest"))
        .await
        .unwrap();
    assert_eq!(tags.tags, ["v1"]);
    let (names, _) = container::catalog(f.ctx(), &Actor::Anonymous, None, None)
        .await
        .unwrap();
    assert_eq!(names, ["alice/app"]);

    // Writing needs rights; a layer a manifest names cannot be deleted.
    assert_eq!(
        container::start_upload(f.ctx(), &bob, &image, None)
            .await
            .unwrap_err(),
        ContainerError::Denied
    );
    assert_eq!(
        container::delete_blob(f.ctx(), &alice, &image, &layer)
            .await
            .unwrap_err(),
        ContainerError::Unsupported
    );
    // Mounting a blob into another image of the same owner.
    let other = ImageRef::parse("alice/second").unwrap();
    let mounted = container::start_upload(f.ctx(), &alice, &other, Some((&layer, &image)))
        .await
        .unwrap();
    assert!(matches!(mounted, Started::Mounted(_)));

    // Deleting by digest takes every tag with it.
    container::delete_manifest(f.ctx(), &alice, &image, &pushed.digest)
        .await
        .unwrap();
    assert_eq!(
        container::get_manifest(f.ctx(), &alice, &image, "v1")
            .await
            .unwrap_err(),
        ContainerError::ManifestUnknown
    );
    // The blobs are unreferenced now; the cleanup (everything made old) removes the ones of `app` but
    // (with every age zero, also the empty images).
    let report = crate::packages::cleanup_for_tests(f.ctx()).await;
    assert!(report.internal_files >= 2, "{report:?}");
    assert!(
        container::blob_stat(f.ctx(), &alice, &image, &layer)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_registry_token_stands_for_its_credentials() {
    use crate::git_auth::GitCredentials;
    use crate::users::Password;
    let f = Fixture::new().await;
    let anonymous = packages::issue_registry_token(f.ctx(), &GitCredentials::None, None)
        .await
        .unwrap();
    let actor = packages::authenticate_registry(
        f.ctx(),
        &GitCredentials::Bearer(Password::new(&anonymous.token)),
        None,
    )
    .await
    .unwrap();
    assert_eq!(actor, Actor::Anonymous);
    let bad =
        packages::authenticate_registry(f.ctx(), &GitCredentials::Bearer(Password::new("cvr_00")), None)
            .await;
    assert_eq!(bad.unwrap_err(), Error::Unauthenticated);
}
