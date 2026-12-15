//! Deploy keys (E05.7): the service (who may manage them, validation, uniqueness over user and deploy
//! keys, paging, events), the actor of a deploy key (it reads or also pushes its one repository and nothing
//! else) and the SSH login that finds them. The proof over a real SSH connection is in
//! `cove-test/tests/git_ssh_deploy.rs`.

use super::repos::{Fixture, user};
use super::ssh_keys::{ED25519, ED25519_FP, P256, P256_FP, P384, RSA3072};
use crate::collaborators::{self, AddCollaborator, Role};
use crate::events::Event;
use crate::git_auth::{self, GitNeed};
use crate::repos::{self, RepoRef, Visibility};
use crate::ssh_keys::{self, AddDeployKey, AddSshKey, DeployKeyInfo};
use crate::{Actor, ActorRef, Error, PageRequest, RepoId, SshKeyId, codes};

fn add(repo: RepoId, key: &str, write: bool) -> AddDeployKey {
    AddDeployKey {
        repo: repo.into(),
        title: None,
        key: key.to_owned(),
        write,
    }
}

async fn actor_of_key(f: &Fixture, fingerprint: &str) -> Actor {
    ssh_keys::authenticate_deploy_fingerprint(f.ctx(), fingerprint)
        .await
        .unwrap()
        .0
}

async fn may(f: &Fixture, actor: &Actor, repo: &RepoRef, need: GitNeed) -> Result<(), Error> {
    git_auth::authorize(f.ctx(), actor, repo.clone(), need)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn admins_add_list_fetch_and_delete_deploy_keys() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "secret", Visibility::Private).await;
    let alice = user(f.alice, false);
    f.take_events();

    // Read-only is the default; the comment of the line becomes the title.
    let read = ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, ED25519, false))
        .await
        .unwrap();
    assert_eq!(read.title, "k_ed25519_256@test");
    assert!(read.read_only);
    assert_eq!(read.repository, repo.id);
    assert_eq!(read.fingerprint, ED25519_FP);
    assert_eq!(read.created_by, Some(f.alice));
    assert_eq!(read.last_used_at, None);
    let written = ssh_keys::add_deploy_key(
        f.ctx(),
        &alice,
        AddDeployKey {
            repo: RepoRef::name("alice", "secret"),
            title: Some("  CI  ".into()),
            key: P256.to_owned(),
            write: true,
        },
    )
    .await
    .unwrap();
    assert_eq!((written.title.as_str(), written.read_only), ("CI", false));
    assert_eq!(written.fingerprint, P256_FP);

    let events = f.take_events();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].actor, ActorRef::User { user: f.alice });
    match &events[0].event {
        Event::DeployKeyAdded(change) => {
            assert_eq!(change.key_id, read.id);
            assert_eq!(change.repository, repo.id);
            assert_eq!(change.fingerprint, ED25519_FP);
            assert!(change.read_only);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(events[0].event.kind(), "deploy_key.added");

    // Listed oldest first, in pages; fetched one by one.
    let mut seen: Vec<DeployKeyInfo> = Vec::new();
    let mut page = PageRequest::first().with_limit(1);
    loop {
        let got = ssh_keys::list_deploy_keys(f.ctx(), &alice, repo.id.into(), page)
            .await
            .unwrap();
        seen.extend(got.items);
        match got.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor).with_limit(1),
            None => break,
        }
    }
    assert_eq!(seen, vec![read.clone(), written.clone()]);
    let one = ssh_keys::get_deploy_key(f.ctx(), &alice, repo.id.into(), written.id)
        .await
        .unwrap();
    assert_eq!(one, written);

    // Deleting stops the key at once and is an event.
    ssh_keys::delete_deploy_key(f.ctx(), &alice, repo.id.into(), read.id)
        .await
        .unwrap();
    assert_eq!(
        ssh_keys::get_deploy_key(f.ctx(), &alice, repo.id.into(), read.id).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        ssh_keys::authenticate_deploy_fingerprint(f.ctx(), ED25519_FP)
            .await
            .map(|_| ()),
        Err(Error::Unauthenticated)
    );
    let events = f.take_events();
    assert!(matches!(&events[..], [e] if e.event.kind() == "deploy_key.deleted"));
    assert_eq!(
        ssh_keys::delete_deploy_key(f.ctx(), &alice, repo.id.into(), read.id).await,
        Err(Error::NotFound)
    );
    // The key can be added again.
    ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, ED25519, false))
        .await
        .unwrap();
}

#[tokio::test]
async fn invalid_keys_and_titles_are_refused_by_their_code() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "r", Visibility::Private).await;
    let alice = user(f.alice, false);
    let refused = |field: &'static str, code: &'static str| Error::invalid(field, code);
    for (key, code) in [
        ("", codes::REQUIRED),
        ("not a key", codes::INVALID),
        ("ssh-ed25519 AAAA", codes::INVALID),
        ("ssh-xmss AAAAAA x", codes::UNSUPPORTED_KEY_TYPE),
        (super::ssh_keys::RSA2048, codes::WEAK_KEY),
    ] {
        assert_eq!(
            ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, key, false))
                .await
                .map(|_| ()),
            Err(refused("key", code)),
            "{key}"
        );
    }
    let long = AddDeployKey {
        title: Some("x".repeat(101)),
        ..add(repo.id, ED25519, false)
    };
    assert_eq!(
        ssh_keys::add_deploy_key(f.ctx(), &alice, long).await.map(|_| ()),
        Err(refused("title", codes::TOO_LONG))
    );
    // RSA 3072 and ECDSA are fine.
    for key in [RSA3072, P384] {
        ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, key, false))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_key_is_either_a_user_key_or_a_deploy_key_and_only_once() {
    let f = Fixture::new().await;
    let one = f.create(f.alice, "one", Visibility::Private).await;
    let two = f.create(f.alice, "two", Visibility::Private).await;
    let alice = user(f.alice, false);
    let bob = user(f.bob, false);

    // A deploy key is no user key, whoever adds it and wherever.
    ssh_keys::add_deploy_key(f.ctx(), &alice, add(one.id, ED25519, false))
        .await
        .unwrap();
    let taken = Err(Error::conflict(codes::KEY_TAKEN));
    assert_eq!(
        ssh_keys::add_deploy_key(f.ctx(), &alice, add(one.id, ED25519, true))
            .await
            .map(|_| ()),
        taken
    );
    assert_eq!(
        ssh_keys::add_deploy_key(f.ctx(), &alice, add(two.id, ED25519, false))
            .await
            .map(|_| ()),
        taken
    );
    let as_user = ssh_keys::add_key(
        f.ctx(),
        &bob,
        AddSshKey {
            key: ED25519.to_owned(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(as_user.map(|_| ()), taken);

    // And a user key is no deploy key.
    ssh_keys::add_key(
        f.ctx(),
        &bob,
        AddSshKey {
            key: P256.to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        ssh_keys::add_deploy_key(f.ctx(), &alice, add(one.id, P256, false))
            .await
            .map(|_| ()),
        taken
    );
    // The SSH lookups of the two kinds never find each other's keys.
    assert!(
        ssh_keys::is_known_deploy_fingerprint(f.ctx(), ED25519_FP)
            .await
            .unwrap()
    );
    assert!(
        !ssh_keys::is_known_deploy_fingerprint(f.ctx(), P256_FP)
            .await
            .unwrap()
    );
    assert!(!ssh_keys::is_known_fingerprint(f.ctx(), ED25519_FP).await.unwrap());
    assert!(ssh_keys::is_known_fingerprint(f.ctx(), P256_FP).await.unwrap());
}

#[tokio::test]
async fn a_repository_holds_at_most_fifty_deploy_keys() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "r", Visibility::Private).await;
    // Fill the table directly: generating fifty valid key lines is not what is tested.
    let mut tx = f.ctx().store().write().await.unwrap();
    for n in 0..ssh_keys::DEPLOY_KEYS_PER_REPOSITORY_MAX {
        cove_store::ssh_keys::insert_deploy_key(
            &mut tx,
            &cove_store::ssh_keys::NewDeployKey {
                repository_id: repo.id,
                created_by: None,
                read_only: true,
                title: "t",
                key_type: "ssh-ed25519",
                bits: 256,
                fingerprint: &format!("SHA256:fake{n}"),
                public_key: "ssh-ed25519 AAAA",
                now: f.ctx().now(),
            },
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(
        ssh_keys::add_deploy_key(f.ctx(), &user(f.alice, false), add(repo.id, ED25519, false))
            .await
            .map(|_| ()),
        Err(Error::conflict(codes::LIMIT_REACHED))
    );
}

#[tokio::test]
async fn only_admins_of_the_repository_manage_its_deploy_keys() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "secret", Visibility::Private).await;
    let alice = user(f.alice, false);
    let key = ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, ED25519, false))
        .await
        .unwrap();
    let id: RepoRef = repo.id.into();

    // A stranger does not know the private repository; a reader and a writer know it but may not.
    let bob = user(f.bob, false);
    assert_eq!(
        ssh_keys::list_deploy_keys(f.ctx(), &bob, id.clone(), PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    collaborators::add_collaborator(
        f.ctx(),
        &alice,
        AddCollaborator {
            repo: repo.id.into(),
            user: f.bob.into(),
            role: Role::Read,
        },
    )
    .await
    .unwrap();
    for role in [Role::Read, Role::Write] {
        collaborators::set_collaborator_role(
            f.ctx(),
            &alice,
            collaborators::SetCollaboratorRole {
                repo: repo.id.into(),
                user: f.bob.into(),
                role,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            ssh_keys::list_deploy_keys(f.ctx(), &bob, id.clone(), PageRequest::first())
                .await
                .map(|_| ()),
            Err(Error::Forbidden)
        );
        assert_eq!(
            ssh_keys::get_deploy_key(f.ctx(), &bob, id.clone(), key.id)
                .await
                .map(|_| ()),
            Err(Error::Forbidden)
        );
        assert_eq!(
            ssh_keys::add_deploy_key(f.ctx(), &bob, add(repo.id, P256, false))
                .await
                .map(|_| ()),
            Err(Error::Forbidden)
        );
        assert_eq!(
            ssh_keys::delete_deploy_key(f.ctx(), &bob, id.clone(), key.id).await,
            Err(Error::Forbidden)
        );
    }
    // An admin collaborator, an administrator of the instance and System may.
    collaborators::set_collaborator_role(
        f.ctx(),
        &alice,
        collaborators::SetCollaboratorRole {
            repo: repo.id.into(),
            user: f.bob.into(),
            role: Role::Admin,
        },
    )
    .await
    .unwrap();
    for actor in [bob.clone(), user(f.admin, true), Actor::System] {
        ssh_keys::list_deploy_keys(f.ctx(), &actor, id.clone(), PageRequest::first())
            .await
            .unwrap();
    }
    // Nobody signed in does not know the private repository.
    assert_eq!(
        ssh_keys::list_deploy_keys(f.ctx(), &Actor::Anonymous, id.clone(), PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn tokens_need_the_repository_scope_and_a_key_belongs_to_its_repository() {
    let f = Fixture::new().await;
    let one = f.create(f.alice, "one", Visibility::Private).await;
    let two = f.create(f.alice, "two", Visibility::Private).await;
    let alice = user(f.alice, false);
    let key = ssh_keys::add_deploy_key(f.ctx(), &alice, add(one.id, ED25519, false))
        .await
        .unwrap();

    let read = super::repos::token(f.alice, false, "read:repository", None, false);
    let write = super::repos::token(f.alice, false, "write:repository", None, false);
    let other_scope = super::repos::token(f.alice, false, "write:user", None, false);
    let read_only = super::repos::token(f.alice, false, "write:repository", None, true);
    ssh_keys::list_deploy_keys(f.ctx(), &read, one.id.into(), PageRequest::first())
        .await
        .unwrap();
    ssh_keys::get_deploy_key(f.ctx(), &read, one.id.into(), key.id)
        .await
        .unwrap();
    assert_eq!(
        ssh_keys::add_deploy_key(f.ctx(), &read, add(one.id, P256, false))
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    assert_eq!(
        ssh_keys::add_deploy_key(f.ctx(), &read_only, add(one.id, P256, false))
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    assert!(
        ssh_keys::list_deploy_keys(f.ctx(), &other_scope, one.id.into(), PageRequest::first())
            .await
            .is_err()
    );
    ssh_keys::add_deploy_key(f.ctx(), &write, add(one.id, P256, false))
        .await
        .unwrap();

    // The key of one repository is not found through another, nor a user key through any.
    assert_eq!(
        ssh_keys::get_deploy_key(f.ctx(), &alice, two.id.into(), key.id)
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    assert_eq!(
        ssh_keys::delete_deploy_key(f.ctx(), &alice, two.id.into(), key.id).await,
        Err(Error::NotFound)
    );
    let user_key = ssh_keys::add_key(
        f.ctx(),
        &alice,
        AddSshKey {
            key: P384.to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        ssh_keys::get_deploy_key(f.ctx(), &alice, one.id.into(), user_key.id)
            .await
            .map(|_| ()),
        Err(Error::NotFound)
    );
    assert_eq!(
        ssh_keys::delete_deploy_key(f.ctx(), &alice, one.id.into(), SshKeyId::new(user_key.id.get())).await,
        Err(Error::NotFound)
    );
    // And the other way round: the user key service does not show a deploy key.
    assert_eq!(
        ssh_keys::get_key(f.ctx(), &alice, key.id).await.map(|_| ()),
        Err(Error::NotFound)
    );
    assert_eq!(
        ssh_keys::delete_key(f.ctx(), &alice, key.id).await,
        Err(Error::NotFound)
    );
}

#[tokio::test]
async fn the_actor_of_a_deploy_key_reads_or_pushes_its_repository_and_nothing_else() {
    let f = Fixture::new().await;
    let secret = f.create(f.alice, "secret", Visibility::Private).await;
    let other = f.create(f.alice, "other", Visibility::Private).await;
    let public = f.create(f.alice, "public", Visibility::Public).await;
    let alice = user(f.alice, false);
    let read = ssh_keys::add_deploy_key(f.ctx(), &alice, add(secret.id, ED25519, false))
        .await
        .unwrap();
    let write = ssh_keys::add_deploy_key(f.ctx(), &alice, add(secret.id, P256, true))
        .await
        .unwrap();
    let reader = actor_of_key(&f, &read.fingerprint).await;
    let writer = actor_of_key(&f, &write.fingerprint).await;
    assert_eq!(reader.reference(), ActorRef::DeployKey { key: read.id });
    assert!(reader.is_read_only() && !writer.is_read_only());
    assert_eq!(reader.user_id(), None);

    let secret_ref: RepoRef = secret.id.into();
    // The read-only key fetches but may not push: it knows the repository, so Forbidden.
    may(&f, &reader, &secret_ref, GitNeed::Fetch).await.unwrap();
    assert_eq!(
        may(&f, &reader, &secret_ref, GitNeed::Push).await,
        Err(Error::Forbidden)
    );
    may(&f, &writer, &secret_ref, GitNeed::Fetch).await.unwrap();
    may(&f, &writer, &secret_ref, GitNeed::Push).await.unwrap();
    // By name as well.
    may(&f, &writer, &RepoRef::name("Alice", "SECRET"), GitNeed::Push)
        .await
        .unwrap();

    // No other repository: not found, public or private, by name or id, fetch or push.
    for target in [
        RepoRef::from(other.id),
        RepoRef::from(public.id),
        RepoRef::name("alice", "other"),
    ] {
        for key in [&reader, &writer] {
            for need in [GitNeed::Fetch, GitNeed::Push] {
                assert_eq!(
                    may(&f, key, &target, need).await,
                    Err(Error::NotFound),
                    "{target:?}"
                );
            }
        }
    }
    // A repository that does not exist looks the same.
    assert_eq!(
        may(&f, &writer, &RepoRef::name("alice", "nothing"), GitNeed::Fetch).await,
        Err(Error::NotFound)
    );

    // Nothing but the code: no settings, no listing, no key management, no other services.
    assert!(
        repos::get_repository(f.ctx(), &writer, secret.id.into())
            .await
            .is_ok()
    );
    assert!(
        repos::get_repository(f.ctx(), &writer, other.id.into())
            .await
            .is_err()
    );
    assert_eq!(
        repos::list_repositories(f.ctx(), &writer, Default::default(), PageRequest::first())
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
    assert!(
        ssh_keys::list_deploy_keys(f.ctx(), &writer, secret.id.into(), PageRequest::first())
            .await
            .is_err()
    );
    assert!(
        ssh_keys::add_deploy_key(f.ctx(), &writer, add(secret.id, RSA3072, true))
            .await
            .is_err()
    );
    assert!(
        collaborators::list_collaborators(f.ctx(), &writer, secret.id.into(), PageRequest::first())
            .await
            .is_err()
    );
    assert!(
        repos::archive_repository(f.ctx(), &writer, secret.id.into())
            .await
            .is_err()
    );
    assert!(
        ssh_keys::list_keys(f.ctx(), &writer, Default::default(), PageRequest::first())
            .await
            .is_err()
    );
    assert_eq!(
        crate::users::get_user(f.ctx(), &writer, f.alice.into())
            .await
            .map(|_| ()),
        Err(Error::Forbidden)
    );
}

#[tokio::test]
async fn a_deploy_key_cannot_push_to_an_archived_repository_and_dies_with_it() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "r", Visibility::Private).await;
    let alice = user(f.alice, false);
    let key = ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, ED25519, true))
        .await
        .unwrap();
    let actor = actor_of_key(&f, &key.fingerprint).await;
    let target: RepoRef = repo.id.into();

    repos::archive_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    may(&f, &actor, &target, GitNeed::Fetch).await.unwrap();
    assert_eq!(
        may(&f, &actor, &target, GitNeed::Push).await,
        Err(Error::conflict(codes::REPOSITORY_ARCHIVED))
    );
    // Deleting the repository deletes its keys.
    repos::delete_repository(f.ctx(), &alice, repo.id.into())
        .await
        .unwrap();
    assert_eq!(
        ssh_keys::authenticate_deploy_fingerprint(f.ctx(), &key.fingerprint)
            .await
            .map(|_| ()),
        Err(Error::Unauthenticated)
    );
    assert!(
        !ssh_keys::is_known_deploy_fingerprint(f.ctx(), &key.fingerprint)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn the_use_of_a_deploy_key_is_recorded_once_a_minute() {
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "r", Visibility::Private).await;
    let alice = user(f.alice, false);
    let key = ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, ED25519, false))
        .await
        .unwrap();
    // An offer records nothing.
    assert!(
        ssh_keys::is_known_deploy_fingerprint(f.ctx(), &key.fingerprint)
            .await
            .unwrap()
    );
    let shown = || ssh_keys::get_deploy_key(f.ctx(), &alice, repo.id.into(), key.id);
    assert_eq!(shown().await.unwrap().last_used_at, None);
    let (_, title) = ssh_keys::authenticate_deploy_fingerprint(f.ctx(), &key.fingerprint)
        .await
        .unwrap();
    assert_eq!(title, "k_ed25519_256@test");
    assert!(shown().await.unwrap().last_used_at.is_some());
}

#[tokio::test]
async fn the_ssh_login_finds_user_keys_and_deploy_keys() {
    use crate::git_ssh;
    let f = Fixture::new().await;
    let repo = f.create(f.alice, "r", Visibility::Private).await;
    let alice = user(f.alice, false);
    let deploy = ssh_keys::add_deploy_key(f.ctx(), &alice, add(repo.id, ED25519, true))
        .await
        .unwrap();
    ssh_keys::add_key(
        f.ctx(),
        &alice,
        AddSshKey {
            key: P256.to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ip = Some("192.0.2.7".parse().unwrap());

    // Offers: both kinds are known, others are not.
    assert!(git_ssh::login(f.ctx(), ED25519_FP, false, ip).await.is_some());
    assert!(git_ssh::login(f.ctx(), P256_FP, false, ip).await.is_some());
    assert!(
        git_ssh::login(f.ctx(), "SHA256:unknown", false, ip)
            .await
            .is_none()
    );

    // Verified: the user key is the user, the deploy key is bound to its repository.
    let login = git_ssh::login(f.ctx(), P256_FP, true, ip).await.unwrap();
    assert_eq!(login.actor.user_id(), Some(f.alice));
    assert_eq!(login.name, "alice");
    let login = git_ssh::login(f.ctx(), ED25519_FP, true, ip).await.unwrap();
    assert_eq!(login.actor.reference(), ActorRef::DeployKey { key: deploy.id });
    assert_eq!(login.name, "deploy key k_ed25519_256@test");
    assert!(
        git_ssh::login(f.ctx(), "SHA256:unknown", true, ip)
            .await
            .is_none()
    );
}
