//! Signing keys, signature verification, instance signing and the rule for signed commits (E20.4 to
//! E20.7). The OpenPGP fixtures in `signing/testdata` were made with GnuPG at development time; no
//! program runs in the tests.

use cove_git::signature::{RawSignature, SignatureFormat, SignedKind, SignedObject};
use ssh_key::private::{Ed25519Keypair, KeypairData};
use ssh_key::{HashAlg, LineEnding, PrivateKey, SshSig};

use super::pulls::World;
use super::repos::user;
use crate::protection::{self, CreateProtectionRule, RuleKind};
use crate::signing::{
    self, AddSigningKey, InstanceRule, SignatureState, TrustModel, UpdateSigningSettings, add_signing_key,
    delete_signing_key, list_signing_keys,
};
use crate::{Error, PageRequest, codes};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/src/signing/testdata/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn object(name: &str, committer: &str) -> SignedObject {
    SignedObject {
        id: "a".repeat(40),
        kind: SignedKind::Commit,
        signature: Some(RawSignature {
            format: SignatureFormat::OpenPgp,
            signature: fixture(&format!("{name}.sig")).into_bytes(),
            payload: fixture("payload.txt").into_bytes(),
        }),
        committer_email: committer.to_owned(),
        author_email: committer.to_owned(),
    }
}

async fn add(w: &World, who: &crate::Actor, key: String) -> Result<signing::SigningKeyInfo, Error> {
    add_signing_key(
        w.ctx(),
        who,
        AddSigningKey {
            key: Some(key),
            ..AddSigningKey::default()
        },
    )
    .await
}

async fn reason(w: &World, o: SignedObject) -> (SignatureState, String) {
    let r = signing::verify_signed_objects(w.ctx(), &[o]).await.unwrap();
    (r[0].state, r[0].reason.clone())
}

#[tokio::test]
async fn openpgp_keys_are_registered_checked_listed_and_deleted() {
    let w = World::new().await;
    let bob = user(w.f.bob, false);
    let key = add(&w, &w.alice, fixture("ed25519.pub.asc")).await.unwrap();
    assert_eq!(key.kind, "openpgp");
    assert_eq!(key.key_type, "ed25519");
    assert_eq!(key.fingerprint.len(), 40);
    assert_eq!(key.title, "Alice <alice@example.com>");
    assert_eq!(key.addresses.len(), 1);
    assert_eq!(key.addresses[0].email, "alice@example.com");
    assert!(key.addresses[0].verified, "alice's address is verified");

    // The same key is not another account's.
    let taken = add(&w, &bob, fixture("ed25519.pub.asc")).await.unwrap_err();
    assert_eq!(taken, Error::conflict(codes::KEY_TAKEN));
    // Garbage and secret keys are refused.
    assert!(matches!(
        add(&w, &bob, "nonsense".into()).await,
        Err(Error::Invalid { .. })
    ));
    let secret = "-----BEGIN PGP PRIVATE KEY BLOCK-----\n\nAAAA\n-----END PGP PRIVATE KEY BLOCK-----\n";
    match add(&w, &bob, secret.into()).await.unwrap_err() {
        Error::Invalid { fields } => assert_eq!(fields[0].code, codes::SECRET_KEY),
        other => panic!("{other:?}"),
    }
    // Adding it again updates, it does not duplicate.
    add(&w, &w.alice, fixture("ed25519.pub.asc")).await.unwrap();
    let list = list_signing_keys(w.ctx(), &w.alice, None, PageRequest::default())
        .await
        .unwrap();
    assert_eq!(list.items.len(), 1);
    // Others do not see the keys.
    assert!(
        list_signing_keys(
            w.ctx(),
            &bob,
            Some(crate::users::UserRef::Id(w.f.alice)),
            PageRequest::default()
        )
        .await
        .is_err()
    );
    assert_eq!(
        delete_signing_key(w.ctx(), &bob, key.id).await.unwrap_err(),
        Error::NotFound
    );
    delete_signing_key(w.ctx(), &w.alice, key.id).await.unwrap();
    assert!(
        list_signing_keys(w.ctx(), &w.alice, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn openpgp_signatures_are_verified_against_the_registered_keys() {
    let w = World::new().await;
    // Unknown key first: nothing registered yet.
    assert_eq!(
        reason(&w, object("ed25519", "alice@example.com")).await,
        (SignatureState::Unverified, "unknown_key".into())
    );
    for name in ["ed25519", "rsa", "p256", "p384"] {
        let key = add(&w, &w.alice, fixture(&format!("{name}.pub.asc")))
            .await
            .unwrap();
        assert_eq!(
            reason(&w, object(name, "alice@example.com")).await,
            (SignatureState::Verified, "valid".into()),
            "{name}"
        );
        let _ = key;
    }
    // A signature that does not match.
    let mut tampered = object("ed25519", "alice@example.com");
    tampered.signature.as_mut().unwrap().payload.push(b'x');
    assert_eq!(reason(&w, tampered).await.1, "bad_signature");
    // Expired and revoked keys.
    add(&w, &w.alice, fixture("expired.pub.asc")).await.unwrap();
    assert_eq!(
        reason(&w, object("expired", "alice@example.com")).await.1,
        "expired_key"
    );
    add(&w, &w.alice, fixture("revoked.pub.asc")).await.unwrap();
    assert_eq!(
        reason(&w, object("revoked", "alice@example.com")).await.1,
        "revoked_key"
    );
    // An unsigned object.
    let mut unsigned = object("ed25519", "alice@example.com");
    unsigned.signature = None;
    assert_eq!(
        reason(&w, unsigned).await,
        (SignatureState::Unsigned, "unsigned".into())
    );

    // The trust model `committer` wants the committer's address among the key owner's verified ones.
    signing::update_signing_settings(
        w.ctx(),
        &crate::Actor::System,
        UpdateSigningSettings {
            trust_model: Some(TrustModel::Committer),
            ..UpdateSigningSettings::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        reason(&w, object("ed25519", "alice@example.com")).await.1,
        "valid"
    );
    assert_eq!(
        reason(&w, object("ed25519", "mallory@example.com")).await.1,
        "email_mismatch"
    );
}

#[tokio::test]
async fn ssh_signing_keys_verify_ssh_signatures() {
    let w = World::new().await;
    let private = PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&[7u8; 32])), "t").unwrap();
    let line = private.public_key().to_openssh().unwrap();
    let payload = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\nmsg\n".to_vec();
    let pem = SshSig::sign(&private, "git", HashAlg::Sha512, &payload)
        .unwrap()
        .to_pem(LineEnding::LF)
        .unwrap();
    let signed = |payload: &[u8]| SignedObject {
        id: "b".repeat(40),
        kind: SignedKind::Commit,
        signature: Some(RawSignature {
            format: SignatureFormat::Ssh,
            signature: pem.clone().into_bytes(),
            payload: payload.to_vec(),
        }),
        committer_email: "alice@example.com".into(),
        author_email: "alice@example.com".into(),
    };
    assert_eq!(reason(&w, signed(&payload)).await.1, "unknown_key");
    let key = add(&w, &w.alice, line).await.unwrap();
    assert_eq!(key.kind, "ssh");
    assert_eq!(
        reason(&w, signed(&payload)).await,
        (SignatureState::Verified, "valid".into())
    );
    assert_eq!(reason(&w, signed(b"other")).await.1, "bad_signature");
    delete_signing_key(w.ctx(), &w.alice, key.id).await.unwrap();
    assert_eq!(reason(&w, signed(&payload)).await.1, "unknown_key");
}

#[tokio::test]
async fn an_ssh_key_of_the_key_store_can_be_marked_for_signing() {
    let w = World::new().await;
    let stored = crate::ssh_keys::add_key(
        w.ctx(),
        &w.alice,
        crate::ssh_keys::AddSshKey {
            key: super::ssh_keys::ED25519.into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let marked = add_signing_key(
        w.ctx(),
        &w.alice,
        AddSigningKey {
            ssh_key: Some(stored.id.get()),
            ..AddSigningKey::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(marked.ssh_key, Some(stored.id));
    assert_eq!(marked.fingerprint, stored.fingerprint);
    // Deleting the key from the store removes the signing key with it.
    crate::ssh_keys::delete_key(w.ctx(), &w.alice, stored.id)
        .await
        .unwrap();
    assert!(
        list_signing_keys(w.ctx(), &w.alice, None, PageRequest::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn the_instance_signs_what_it_creates_by_rule() {
    let w = World::new().await;
    let bob = user(w.f.bob, false);
    // Never: unsigned.
    let tip = w.push("main", "one.txt", "1\n", "One").await;
    let s = signing::verify_revision(w.ctx(), &w.alice, w.repo.clone(), &tip)
        .await
        .unwrap();
    assert_eq!(s.state, SignatureState::Unsigned);
    // Always: signed with the instance key, verified through it.
    let set = |rule| UpdateSigningSettings {
        instance_rule: Some(rule),
        ..UpdateSigningSettings::default()
    };
    signing::update_signing_settings(w.ctx(), &crate::Actor::System, set(InstanceRule::Always))
        .await
        .unwrap();
    let tip = w.push("main", "two.txt", "2\n", "Two").await;
    let s = signing::verify_revision(w.ctx(), &bob, w.repo.clone(), &tip)
        .await
        .unwrap();
    assert_eq!(
        (s.state, s.reason.as_str()),
        (SignatureState::Verified, "instance_key")
    );
    let published = signing::instance_signing_key(w.ctx()).await.unwrap();
    assert!(published.public_key.starts_with("ssh-ed25519 "));
    assert_eq!(s.key_fingerprint.as_deref(), Some(published.fingerprint.as_str()));
    // Only for verified users: alice has a verified address.
    signing::update_signing_settings(w.ctx(), &crate::Actor::System, set(InstanceRule::VerifiedUsers))
        .await
        .unwrap();
    let tip = w.push("main", "three.txt", "3\n", "Three").await;
    let s = signing::verify_revision(w.ctx(), &w.alice, w.repo.clone(), &tip)
        .await
        .unwrap();
    assert_eq!(s.reason, "instance_key");
    // Only administrators change the settings.
    assert_eq!(
        signing::update_signing_settings(w.ctx(), &bob, set(InstanceRule::Never))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn a_rule_requiring_signed_commits_binds_actors_below_the_administrators() {
    let w = World::new().await;
    let mut input = CreateProtectionRule::new(w.repo.clone(), RuleKind::Branch, "main");
    input.require_signed_commits = true;
    let rule = protection::create_protection_rule(w.ctx(), &w.alice, input)
        .await
        .unwrap();
    assert!(rule.require_signed_commits);
    let bob = user(w.f.bob, false);
    crate::tests::repos_access::collaborate(&w.f, w.repo_id, w.f.bob, crate::repos::Role::Write).await;
    let pattern = protection::signed_commits_rule(w.ctx(), &bob, w.repo_id, "refs/heads/main")
        .await
        .unwrap();
    assert_eq!(pattern.as_deref(), Some("main"));
    // The owner (an administrator of the repository) is exempt unless the rule enforces admins.
    assert_eq!(
        protection::signed_commits_rule(w.ctx(), &w.alice, w.repo_id, "refs/heads/main")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        protection::signed_commits_rule(w.ctx(), &bob, w.repo_id, "refs/heads/other")
            .await
            .unwrap(),
        None
    );
}
