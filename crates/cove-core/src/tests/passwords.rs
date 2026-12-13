//! Password rules and hashing (E04.1).

use cove_store::meta;

use super::{TEST_PARAMS, TestCtx};
use crate::users::password::{self, PARAMS_KEY, Passwords, Verified};
use crate::users::{CreateUser, Password, PasswordParams};
use crate::{Ctx, CtxError, Error, FieldError, codes};

#[test]
fn password_rules() {
    let check = |text: &str| password::check_password(&Password::from(text));
    assert_eq!(check("Tr0ub4dor&3"), Ok(()));
    assert_eq!(check("correct horse battery staple"), Ok(()));
    assert_eq!(check("eight ch"), Ok(()));
    assert_eq!(check("seven c"), Err(codes::TOO_SHORT));
    assert_eq!(check(""), Err(codes::TOO_SHORT));
    // Characters, not bytes, count.
    assert_eq!(check("äöüäöüä"), Err(codes::TOO_SHORT));
    assert_eq!(check("äöüäöüäö"), Ok(()));
    assert_eq!(check(&"x".repeat(255)), Ok(()));
    assert_eq!(check(&"x".repeat(256)), Err(codes::TOO_LONG));
    // The list of common passwords, without regard to case.
    for common in [
        "password",
        "12345678",
        "iloveyou",
        "PassWord",
        "QWERTYUIOP",
        "baseball",
    ] {
        assert_eq!(check(common), Err(codes::TOO_COMMON), "{common}");
    }
}

#[test]
fn passwords_never_show_in_debug_output() {
    let input = CreateUser {
        name: "alice".into(),
        password: Some(Password::from("s3cret-passw0rd")),
        ..Default::default()
    };
    let debug = format!("{input:?}");
    assert!(!debug.contains("s3cret"), "{debug}");
    assert!(debug.contains("Password(***)"), "{debug}");
}

#[test]
fn parameters_round_trip_through_their_stored_form() {
    assert_eq!(PasswordParams::DEFAULT.to_meta(), "m=19456,t=2,p=1");
    assert_eq!(
        PasswordParams::from_meta("m=19456,t=2,p=1"),
        Some(PasswordParams::DEFAULT)
    );
    assert_eq!(PasswordParams::from_meta("p=1,m=64,t=1"), Some(TEST_PARAMS));
    for bad in [
        "",
        "m=64,t=1",
        "m=64,t=1,p=1,x=2",
        "m=x,t=1,p=1",
        "m=4,t=1,p=1",
        "m=64,t=0,p=1",
    ] {
        assert_eq!(PasswordParams::from_meta(bad), None, "{bad}");
    }
}

#[test]
fn parameters_have_bounds() {
    let invalid = |params: PasswordParams| params.validate().unwrap_err();
    let field = |name: &'static str| Error::Invalid {
        fields: vec![FieldError::new(name, codes::OUT_OF_RANGE)],
    };
    assert_eq!(PasswordParams::DEFAULT.validate(), Ok(()));
    assert_eq!(
        invalid(PasswordParams {
            memory_kib: 15,
            parallelism: 2,
            ..TEST_PARAMS
        }),
        field("memory_kib")
    );
    assert_eq!(
        invalid(PasswordParams {
            memory_kib: PasswordParams::MAX_MEMORY_KIB + 1,
            ..TEST_PARAMS
        }),
        field("memory_kib")
    );
    assert_eq!(
        invalid(PasswordParams {
            iterations: 0,
            ..TEST_PARAMS
        }),
        field("iterations")
    );
    assert_eq!(
        invalid(PasswordParams {
            parallelism: 17,
            memory_kib: 1024,
            ..TEST_PARAMS
        }),
        field("parallelism")
    );
}

#[tokio::test]
async fn hashes_are_argon2id_phc_strings_that_verify() {
    let passwords = Passwords::new(TEST_PARAMS);
    let password = Password::from("Tr0ub4dor&3");
    let hash = passwords.hash(&password).await.unwrap();
    assert!(hash.starts_with("$argon2id$v=19$m=64,t=1,p=1$"), "{hash}");
    // A fresh salt every time.
    assert_ne!(passwords.hash(&password).await.unwrap(), hash);

    assert_eq!(
        passwords.verify(&password, Some(&hash)).await.unwrap(),
        Verified::Match { rehash: false }
    );
    assert_eq!(
        passwords
            .verify(&Password::from("tr0ub4dor&3"), Some(&hash))
            .await
            .unwrap(),
        Verified::Mismatch
    );
    // Missing and unreadable hashes never match.
    assert_eq!(
        passwords.verify(&password, None).await.unwrap(),
        Verified::Mismatch
    );
    assert_eq!(
        passwords.verify(&password, Some("$plain$x")).await.unwrap(),
        Verified::Mismatch
    );

    // With other parameters the same hash still verifies and asks for a rehash.
    passwords.set_params(PasswordParams {
        iterations: 2,
        ..TEST_PARAMS
    });
    assert_eq!(
        passwords.verify(&password, Some(&hash)).await.unwrap(),
        Verified::Match { rehash: true }
    );
}

#[tokio::test]
async fn the_default_parameters_hash_and_verify() {
    let passwords = Passwords::new(PasswordParams::DEFAULT);
    let password = Password::from("Tr0ub4dor&3");
    let hash = passwords.hash(&password).await.unwrap();
    assert!(hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{hash}");
    assert_eq!(
        passwords.verify(&password, Some(&hash)).await.unwrap(),
        Verified::Match { rehash: false }
    );
}

#[tokio::test]
async fn verifying_without_a_hash_does_the_same_work() {
    let passwords = Passwords::new(TEST_PARAMS);
    let password = Password::from("Tr0ub4dor&3");
    let hash = passwords.hash(&password).await.unwrap();
    let before = passwords.work();

    passwords.verify(&password, Some(&hash)).await.unwrap();
    let known = passwords.work();
    passwords.verify(&password, None).await.unwrap();
    let unknown = passwords.work();
    passwords.verify(&password, Some("garbage")).await.unwrap();
    let unreadable = passwords.work();

    // One Argon2 computation each, with the instance's parameters, and no hash made.
    assert_eq!(known.verifications, before.verifications + 1);
    assert_eq!(unknown.verifications, known.verifications + 1);
    assert_eq!(unreadable.verifications, unknown.verifications + 1);
    for work in [known, unknown, unreadable] {
        assert_eq!(work.last_verified, Some(TEST_PARAMS));
        assert_eq!(work.hashes, before.hashes);
    }

    // The dummy follows the parameters.
    let stronger = PasswordParams {
        iterations: 3,
        ..TEST_PARAMS
    };
    passwords.set_params(stronger);
    passwords.verify(&password, None).await.unwrap();
    assert_eq!(passwords.work().last_verified, Some(stronger));
}

#[tokio::test]
async fn a_new_instance_stores_its_parameters_and_keeps_them() {
    let t = TestCtx::new().await;
    assert_eq!(
        meta::get(t.store.reader(), PARAMS_KEY).await.unwrap().as_deref(),
        Some("m=64,t=1,p=1")
    );
    // A later start reads the stored parameters; the initial ones no longer matter.
    let again = Ctx::builder(t.store.clone())
        .initial_password_params(PasswordParams::DEFAULT)
        .build()
        .await
        .unwrap();
    assert_eq!(again.passwords().params(), TEST_PARAMS);
}

#[tokio::test]
async fn unreadable_stored_parameters_stop_the_start() {
    let t = TestCtx::new().await;
    let mut tx = t.store.write().await.unwrap();
    meta::set(&mut tx, PARAMS_KEY, "m=1", crate::Timestamp::now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let error = Ctx::builder(t.store.clone()).build().await.unwrap_err();
    assert!(
        matches!(error, CtxError::InvalidSetting { key } if key == PARAMS_KEY),
        "{error:?}"
    );
}
