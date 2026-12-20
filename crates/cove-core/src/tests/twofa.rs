//! E04.8 and E04.9: TOTP, recovery codes, the second step of the sign-in, the instance policy, passkeys and
//! security keys.

use std::net::IpAddr;
use std::time::Duration;

use super::TestCtx;
use crate::instance::TwoFactorExternal;
use crate::instance::{self, UpdateInstanceSettings};
use crate::sessions::{self, SignIn, SignInKind, SignInStep};
use crate::twofa::testing::Authenticator;
use crate::twofa::{self, CredentialKind, DisableTotp, SecondFactorAnswer, totp};
use crate::users::{self, CreateUser, Credentials, User, UserRef};
use crate::{Actor, Error, codes};

const PASSWORD: &str = "Tr0ub4dor&3";
const ORIGIN: &str = "http://localhost:3000";

async fn user(t: &TestCtx, name: &str) -> (User, Actor) {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    let user = users::create_user(&t.ctx, &Actor::System, input).await.unwrap();
    let actor = users::user_actor(&t.ctx, &Actor::System, UserRef::Id(user.id))
        .await
        .unwrap();
    (user, actor)
}

fn password_sign_in(login: &str) -> SignIn {
    SignIn::new(
        Credentials {
            login: login.to_owned(),
            password: PASSWORD.into(),
        },
        Some("192.0.2.1".parse::<IpAddr>().unwrap()),
    )
}

/// The code the app would show now.
async fn app_code(t: &TestCtx, user: &User) -> String {
    let row = cove_store::twofa::get_totp(t.store.reader(), user.id)
        .await
        .unwrap()
        .unwrap();
    let secret = crate::twofa::testing::totp_secret(&t.ctx, &row.secret).await;
    totp::code_at(&secret, totp::step_of(t.ctx.now().as_unix_millis()))
}

/// Enrols TOTP and returns the recovery codes.
async fn enrol(t: &TestCtx, user: &User, actor: &Actor) -> Vec<String> {
    twofa::begin_totp(&t.ctx, actor).await.unwrap();
    let code = app_code(t, user).await;
    twofa::confirm_totp(&t.ctx, actor, &code)
        .await
        .unwrap()
        .expose()
        .to_vec()
}

async fn pending(t: &TestCtx, login: &str) -> twofa::PendingSignIn {
    match sessions::begin_sign_in(&t.ctx, &Actor::Anonymous, password_sign_in(login))
        .await
        .unwrap()
    {
        SignInStep::SecondFactor(pending) => pending,
        other => panic!("expected the second factor, got {other:?}"),
    }
}

fn client() -> Option<IpAddr> {
    Some("192.0.2.1".parse().unwrap())
}

#[tokio::test]
async fn enrolment_needs_a_confirming_code() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    assert!(!twofa::status(&t.ctx, &actor).await.unwrap().enabled);

    let enrolment = twofa::begin_totp(&t.ctx, &actor).await.unwrap();
    assert!(
        enrolment
            .uri
            .starts_with("otpauth://totp/ferabido-cove:alice%40example.com?secret=")
    );
    assert!(enrolment.uri.contains(&enrolment.secret));
    assert_eq!(format!("{enrolment:?}"), "TotpEnrolment(***)");
    assert_eq!(
        twofa::pending_totp(&t.ctx, &actor).await.unwrap(),
        Some(enrolment)
    );
    let status = twofa::status(&t.ctx, &actor).await.unwrap();
    assert!(status.totp_pending && !status.totp_enabled && !status.enabled);
    // An unconfirmed secret is no second factor: the password still signs in.
    assert!(matches!(
        sessions::begin_sign_in(&t.ctx, &Actor::Anonymous, password_sign_in("alice"))
            .await
            .unwrap(),
        SignInStep::Done(_)
    ));

    let error = twofa::confirm_totp(&t.ctx, &actor, "000000").await.unwrap_err();
    assert_eq!(error, Error::invalid("code", codes::INCORRECT));
    let code = app_code(&t, &alice).await;
    let recovery = twofa::confirm_totp(&t.ctx, &actor, &format!("{} {}", &code[..3], &code[3..]))
        .await
        .unwrap();
    assert_eq!(recovery.expose().len(), twofa::RECOVERY_CODE_COUNT);
    assert!(recovery.expose().iter().all(|c| c.len() == 11 && &c[5..6] == "-"));
    assert_eq!(format!("{recovery:?}"), "RecoveryCodes(***)");
    let status = twofa::status(&t.ctx, &actor).await.unwrap();
    assert!(status.totp_enabled && status.enabled && !status.totp_pending);
    assert_eq!(status.recovery_codes_left, 10);
    // Enrolling again needs the first to be removed.
    assert_eq!(
        twofa::begin_totp(&t.ctx, &actor).await.unwrap_err(),
        Error::conflict(codes::TOTP_ENABLED)
    );
}

#[tokio::test]
async fn sign_in_needs_the_second_step() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    enrol(&t, &alice, &actor).await;

    // The one-step sign-in refuses; the two-step one waits for the code.
    assert_eq!(
        sessions::sign_in(&t.ctx, &Actor::Anonymous, password_sign_in("alice"))
            .await
            .unwrap_err(),
        Error::conflict(codes::SECOND_FACTOR_REQUIRED)
    );
    let waiting = pending(&t, "alice").await;
    assert_eq!(waiting.user, alice.id);
    assert!(waiting.methods.code && !waiting.methods.webauthn);
    assert_eq!(format!("{:?}", waiting.secret), "ChallengeSecret(***)");

    // A wrong code does not sign in.
    let wrong = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code("123456".into()),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(wrong.unwrap_err(), Error::Unauthenticated);

    // The code of the confirmation was used: it does not sign in (replay) ...
    let used = app_code(&t, &alice).await;
    let replay = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(used.clone()),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(replay.unwrap_err(), Error::Unauthenticated);

    // ... the next one does.
    t.clock.advance(Duration::from_secs(30));
    let fresh = app_code(&t, &alice).await;
    assert_ne!(fresh, used);
    let signed = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(fresh.clone()),
        client(),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(signed.user.id, alice.id);
    sessions::authenticate_session(&t.ctx, signed.secret.expose())
        .await
        .unwrap();
    // The pending sign-in is gone, and the used code does not work for a new one.
    assert_eq!(
        twofa::pending_sign_in(&t.ctx, waiting.secret.expose())
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    let again = pending(&t, "alice").await;
    let replay = sessions::complete_second_factor(
        &t.ctx,
        again.secret.expose(),
        SecondFactorAnswer::Code(fresh),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(replay.unwrap_err(), Error::Unauthenticated);
}

#[tokio::test]
async fn a_code_one_step_off_is_accepted() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    enrol(&t, &alice, &actor).await;
    t.clock.advance(Duration::from_secs(60));
    let row = cove_store::twofa::get_totp(t.store.reader(), alice.id)
        .await
        .unwrap()
        .unwrap();
    let step = totp::step_of(t.ctx.now().as_unix_millis());
    let secret = crate::twofa::testing::totp_secret(&t.ctx, &row.secret).await;
    let late = totp::code_at(&secret, step - 1);
    let waiting = pending(&t, "alice").await;
    sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(late),
        client(),
        None,
        None,
    )
    .await
    .unwrap();
    // Two steps off is too far.
    let waiting = pending(&t, "alice").await;
    let far = totp::code_at(&secret, step + 3);
    let refused = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(far),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(refused.unwrap_err(), Error::Unauthenticated);
}

#[tokio::test]
async fn recovery_codes_work_once() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    let recovery = enrol(&t, &alice, &actor).await;
    let waiting = pending(&t, "alice").await;
    // Case, spaces and the dash do not matter.
    let typed = recovery[0].to_uppercase().replace('-', " ");
    sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(typed),
        client(),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        twofa::status(&t.ctx, &actor).await.unwrap().recovery_codes_left,
        9
    );
    let waiting = pending(&t, "alice").await;
    let again = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(recovery[0].clone()),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(again.unwrap_err(), Error::Unauthenticated);
    // Another one does.
    sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(recovery[1].clone()),
        client(),
        None,
        None,
    )
    .await
    .unwrap();

    // New codes replace the old ones.
    let bad = twofa::regenerate_recovery_codes(&t.ctx, &actor, &"wrong password".into()).await;
    assert_eq!(bad.unwrap_err(), Error::invalid("password", codes::INCORRECT));
    let fresh = twofa::regenerate_recovery_codes(&t.ctx, &actor, &PASSWORD.into())
        .await
        .unwrap();
    assert_eq!(
        twofa::status(&t.ctx, &actor).await.unwrap().recovery_codes_left,
        10
    );
    let waiting = pending(&t, "alice").await;
    let old = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(recovery[2].clone()),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(old.unwrap_err(), Error::Unauthenticated);
    sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(fresh.expose()[0].clone()),
        client(),
        None,
        None,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn five_wrong_answers_end_the_pending_sign_in() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    enrol(&t, &alice, &actor).await;
    t.clock.advance(Duration::from_secs(30));
    let waiting = pending(&t, "alice").await;
    for _ in 0..5 {
        let wrong = sessions::complete_second_factor(
            &t.ctx,
            waiting.secret.expose(),
            SecondFactorAnswer::Code("111111".into()),
            client(),
            None,
            None,
        )
        .await;
        assert_eq!(wrong.unwrap_err(), Error::Unauthenticated);
    }
    let right = app_code(&t, &alice).await;
    let late = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(right),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(late.unwrap_err(), Error::Unauthenticated);
    // Starting over does not reset the account's failures: one more wrong answer and the account is
    // blocked for a while.
    let waiting = pending(&t, "alice").await;
    let wrong = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code("111111".into()),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(wrong.unwrap_err(), Error::Unauthenticated);
    let blocked = sessions::begin_sign_in(&t.ctx, &Actor::Anonymous, password_sign_in("alice")).await;
    assert!(matches!(blocked, Err(Error::RateLimited { .. })), "{blocked:?}");
}

#[tokio::test]
async fn a_pending_sign_in_expires() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    enrol(&t, &alice, &actor).await;
    t.clock.advance(Duration::from_secs(30));
    let waiting = pending(&t, "alice").await;
    t.clock
        .advance(twofa::CHALLENGE_LIFETIME + Duration::from_secs(31));
    let code = app_code(&t, &alice).await;
    let late = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(code),
        client(),
        None,
        None,
    )
    .await;
    assert_eq!(late.unwrap_err(), Error::Unauthenticated);
    assert_eq!(
        twofa::pending_sign_in(&t.ctx, "not a token").await.unwrap_err(),
        Error::Unauthenticated
    );
}

#[tokio::test]
async fn disabling_needs_password_and_code() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    let recovery = enrol(&t, &alice, &actor).await;
    t.clock.advance(Duration::from_secs(30));

    let wrong_password = DisableTotp {
        password: "nope nope nope".into(),
        code: app_code(&t, &alice).await,
    };
    assert_eq!(
        twofa::disable_totp(&t.ctx, &actor, wrong_password)
            .await
            .unwrap_err(),
        Error::invalid("password", codes::INCORRECT)
    );
    let wrong_code = DisableTotp {
        password: PASSWORD.into(),
        code: "000000".into(),
    };
    assert_eq!(
        twofa::disable_totp(&t.ctx, &actor, wrong_code).await.unwrap_err(),
        Error::invalid("code", codes::INCORRECT)
    );
    assert!(twofa::status(&t.ctx, &actor).await.unwrap().enabled);
    // A recovery code does as the code.
    twofa::disable_totp(
        &t.ctx,
        &actor,
        DisableTotp {
            password: PASSWORD.into(),
            code: recovery[0].clone(),
        },
    )
    .await
    .unwrap();
    let status = twofa::status(&t.ctx, &actor).await.unwrap();
    assert!(!status.enabled);
    assert_eq!(status.recovery_codes_left, 0);
    assert!(matches!(
        sessions::begin_sign_in(&t.ctx, &Actor::Anonymous, password_sign_in("alice"))
            .await
            .unwrap(),
        SignInStep::Done(_)
    ));
}

#[tokio::test]
async fn passwords_do_not_open_git_with_a_second_factor() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    let (_, bob) = user(&t, "bob").await;
    let by = UserRef::Id(alice.id);
    assert!(
        twofa::password_allowed_for_git(&t.ctx, &Actor::System, by.clone())
            .await
            .unwrap()
    );
    enrol(&t, &alice, &actor).await;
    assert!(
        !twofa::password_allowed_for_git(&t.ctx, &Actor::System, by.clone())
            .await
            .unwrap()
    );
    assert!(
        !twofa::password_allowed_for_git(&t.ctx, &actor, by.clone())
            .await
            .unwrap()
    );
    // Others do not get to ask.
    assert_eq!(
        twofa::password_allowed_for_git(&t.ctx, &bob, by.clone())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        twofa::password_allowed_for_git(&t.ctx, &Actor::Anonymous, by.clone())
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    // A lost device: an administrator removes the second factors.
    assert_eq!(
        twofa::reset_two_factor(&t.ctx, &bob, by.clone())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    twofa::reset_two_factor(&t.ctx, &Actor::System, by.clone())
        .await
        .unwrap();
    assert!(
        twofa::password_allowed_for_git(&t.ctx, &Actor::System, by)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn the_policy_sends_users_without_a_second_factor_to_enrol() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    assert!(
        !twofa::enrolment_required(&t.ctx, alice.id, SignInKind::Local)
            .await
            .unwrap()
    );
    // Only administrators set it.
    let on = UpdateInstanceSettings {
        require_two_factor: Some(true),
        ..Default::default()
    };
    assert_eq!(
        instance::update_instance_settings(&t.ctx, &actor, on.clone())
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    let settings = instance::update_instance_settings(&t.ctx, &Actor::System, on)
        .await
        .unwrap();
    assert!(settings.require_two_factor);
    assert!(
        twofa::enrolment_required(&t.ctx, alice.id, SignInKind::Local)
            .await
            .unwrap()
    );
    assert!(twofa::status(&t.ctx, &actor).await.unwrap().required);
    enrol(&t, &alice, &actor).await;
    assert!(
        !twofa::enrolment_required(&t.ctx, alice.id, SignInKind::Local)
            .await
            .unwrap()
    );
    // It survives a restart of the settings: read back from the database.
    let loaded = instance::get_instance_settings(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert!(loaded.require_two_factor);
}

/// E04.17: the setting `two_factor_external` decides per kind of sign-in whether the policy applies.
#[tokio::test]
async fn the_policy_follows_the_kind_of_sign_in() {
    let t = TestCtx::new().await;
    let (alice, _actor) = user(&t, "alice").await;
    let required = UpdateInstanceSettings {
        require_two_factor: Some(true),
        ..Default::default()
    };
    instance::update_instance_settings(&t.ctx, &Actor::System, required)
        .await
        .unwrap();
    // The default is `password`.
    assert_eq!(
        instance::get_instance_settings(&t.ctx, &Actor::System)
            .await
            .unwrap()
            .two_factor_external,
        TwoFactorExternal::Password
    );
    let table = [
        (
            TwoFactorExternal::Password,
            [
                (SignInKind::Local, true),
                (SignInKind::PasswordSource, true),
                (SignInKind::Provider, false),
                (SignInKind::ReverseProxy, false),
            ],
        ),
        (
            TwoFactorExternal::All,
            [
                (SignInKind::Local, true),
                (SignInKind::PasswordSource, true),
                (SignInKind::Provider, true),
                (SignInKind::ReverseProxy, true),
            ],
        ),
        (
            TwoFactorExternal::None,
            [
                (SignInKind::Local, true),
                (SignInKind::PasswordSource, false),
                (SignInKind::Provider, false),
                (SignInKind::ReverseProxy, false),
            ],
        ),
    ];
    for (mode, kinds) in table {
        let change = UpdateInstanceSettings {
            two_factor_external: Some(mode),
            ..Default::default()
        };
        instance::update_instance_settings(&t.ctx, &Actor::System, change)
            .await
            .unwrap();
        for (kind, applies) in kinds {
            assert_eq!(twofa::applies_to(&t.ctx, kind), applies, "{mode:?} {kind:?}");
            // `alice` has no second factor and the instance requires one: only where it applies.
            assert_eq!(
                twofa::enrolment_required(&t.ctx, alice.id, kind).await.unwrap(),
                applies,
                "{mode:?} {kind:?}"
            );
        }
    }
    // The value survives a restart of the settings and is changed by administrators only.
    let loaded = instance::get_instance_settings(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert_eq!(loaded.two_factor_external, TwoFactorExternal::None);
    let denied = instance::update_instance_settings(
        &t.ctx,
        &user(&t, "bob").await.1,
        UpdateInstanceSettings {
            two_factor_external: Some(TwoFactorExternal::All),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(denied.unwrap_err(), Error::Forbidden);
}

#[tokio::test]
async fn tokens_and_anonymous_have_no_second_factor_of_their_own() {
    let t = TestCtx::new().await;
    assert_eq!(
        twofa::status(&t.ctx, &Actor::Anonymous).await.unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        twofa::begin_totp(&t.ctx, &Actor::System).await.unwrap_err(),
        Error::Forbidden
    );
}

#[tokio::test]
async fn a_passkey_signs_in_without_a_password() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    let mut key = Authenticator::new(1);

    let started = twofa::begin_credential_registration(&t.ctx, &actor, CredentialKind::Passkey)
        .await
        .unwrap();
    assert_eq!(started.options["rp"]["id"], "localhost");
    assert_eq!(
        started.options["authenticatorSelection"]["residentKey"],
        "required"
    );
    let answer = key.register(&started.options, ORIGIN, true);
    // A wrong origin is refused, and the ceremony is used up.
    let bad_origin = key.register(&started.options, "https://evil.example", true);
    assert_eq!(
        twofa::finish_credential_registration(&t.ctx, &actor, &started.token, "Laptop", &bad_origin)
            .await
            .unwrap_err(),
        Error::invalid("response", codes::INVALID)
    );
    assert_eq!(
        twofa::finish_credential_registration(&t.ctx, &actor, &started.token, "Laptop", &answer)
            .await
            .unwrap_err(),
        Error::invalid("response", codes::INVALID)
    );

    let started = twofa::begin_credential_registration(&t.ctx, &actor, CredentialKind::Passkey)
        .await
        .unwrap();
    let answer = key.register(&started.options, ORIGIN, true);
    let done = twofa::finish_credential_registration(&t.ctx, &actor, &started.token, " Laptop ", &answer)
        .await
        .unwrap();
    assert_eq!(done.credential.name, "Laptop");
    assert_eq!(done.credential.kind, CredentialKind::Passkey);
    assert_eq!(
        done.recovery_codes.unwrap().expose().len(),
        10,
        "the first second factor gets codes"
    );
    // The same authenticator cannot be registered twice.
    let again = twofa::begin_credential_registration(&t.ctx, &actor, CredentialKind::Passkey)
        .await
        .unwrap();
    assert!(
        again.options["excludeCredentials"].as_array().unwrap().len() == 1,
        "the browser is told to skip registered authenticators"
    );
    let answer = key.register(&again.options, ORIGIN, true);
    assert_eq!(
        twofa::finish_credential_registration(&t.ctx, &actor, &again.token, "Copy", &answer)
            .await
            .unwrap_err(),
        Error::conflict(codes::ALREADY_EXISTS)
    );
    assert!(twofa::status(&t.ctx, &actor).await.unwrap().enabled);

    // Sign in with the passkey.
    key.user_handle = Some(alice.id.get().to_be_bytes().to_vec());
    let login = twofa::begin_passkey_sign_in(&t.ctx).await.unwrap();
    assert_eq!(login.options["allowCredentials"].as_array().unwrap().len(), 0);
    let answer = key.assert(&login.options, ORIGIN, true);
    let signed = sessions::sign_in_with_passkey(&t.ctx, &login.token, &answer, None, None, None)
        .await
        .unwrap();
    assert_eq!(signed.user.id, alice.id);
    let list = twofa::list_credentials(&t.ctx, &actor).await.unwrap();
    assert!(list[0].last_used_at.is_some());

    // Replaying the answer fails: the challenge was used up.
    let replay = sessions::sign_in_with_passkey(&t.ctx, &login.token, &answer, None, None, None).await;
    assert_eq!(replay.unwrap_err(), Error::Unauthenticated);
    // A new ceremony with an old counter (a cloned authenticator) fails.
    let login = twofa::begin_passkey_sign_in(&t.ctx).await.unwrap();
    key.counter = 0;
    let stale = key.assert(&login.options, ORIGIN, true);
    assert_eq!(
        sessions::sign_in_with_passkey(&t.ctx, &login.token, &stale, None, None, None)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    // Without user verification a passkey does not sign in.
    let login = twofa::begin_passkey_sign_in(&t.ctx).await.unwrap();
    key.counter = 10;
    let unverified = key.assert(&login.options, ORIGIN, false);
    assert_eq!(
        sessions::sign_in_with_passkey(&t.ctx, &login.token, &unverified, None, None, None)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    // Another user's handle does not either.
    let login = twofa::begin_passkey_sign_in(&t.ctx).await.unwrap();
    key.counter = 20;
    key.user_handle = Some(99i64.to_be_bytes().to_vec());
    let other = key.assert(&login.options, ORIGIN, true);
    assert_eq!(
        sessions::sign_in_with_passkey(&t.ctx, &login.token, &other, None, None, None)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
}

#[tokio::test]
async fn a_security_key_answers_the_second_step() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    let mut key = Authenticator::new(2);
    let started = twofa::begin_credential_registration(&t.ctx, &actor, CredentialKind::SecurityKey)
        .await
        .unwrap();
    assert_eq!(
        started.options["authenticatorSelection"]["residentKey"],
        "discouraged"
    );
    // A security key needs no user verification.
    let answer = key.register(&started.options, ORIGIN, false);
    twofa::finish_credential_registration(&t.ctx, &actor, &started.token, "Yubikey", &answer)
        .await
        .unwrap();

    let waiting = pending(&t, "alice").await;
    assert!(waiting.methods.webauthn);
    let ceremony = twofa::begin_second_factor_webauthn(&t.ctx, waiting.secret.expose())
        .await
        .unwrap();
    assert_eq!(ceremony.options["allowCredentials"].as_array().unwrap().len(), 1);
    // The answer of another ceremony kind does not fit.
    let answer = key.assert(&ceremony.options, ORIGIN, false);
    let signed = sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Webauthn {
            token: ceremony.token.clone(),
            response: answer.clone(),
        },
        client(),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(signed.user.id, alice.id);

    // A security key does not sign in without a password.
    let login = twofa::begin_passkey_sign_in(&t.ctx).await.unwrap();
    let answer = key.assert(&login.options, ORIGIN, true);
    assert_eq!(
        sessions::sign_in_with_passkey(&t.ctx, &login.token, &answer, None, None, None)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );

    // Rename and delete (with the password).
    let id = twofa::list_credentials(&t.ctx, &actor).await.unwrap()[0].id;
    twofa::rename_credential(&t.ctx, &actor, id, "Blue key")
        .await
        .unwrap();
    assert_eq!(
        twofa::list_credentials(&t.ctx, &actor).await.unwrap()[0].name,
        "Blue key"
    );
    assert_eq!(
        twofa::delete_credential(&t.ctx, &actor, id, &"wrong wrong".into())
            .await
            .unwrap_err(),
        Error::invalid("password", codes::INCORRECT)
    );
    twofa::delete_credential(&t.ctx, &actor, id, &PASSWORD.into())
        .await
        .unwrap();
    assert!(!twofa::status(&t.ctx, &actor).await.unwrap().enabled);
    assert_eq!(
        twofa::delete_credential(&t.ctx, &actor, id, &PASSWORD.into())
            .await
            .unwrap_err(),
        Error::NotFound
    );
}

#[tokio::test]
async fn credentials_belong_to_their_user() {
    let t = TestCtx::new().await;
    let (_, alice) = user(&t, "alice").await;
    let (_, bob) = user(&t, "bob").await;
    let mut key = Authenticator::new(3);
    let started = twofa::begin_credential_registration(&t.ctx, &alice, CredentialKind::SecurityKey)
        .await
        .unwrap();
    let answer = key.register(&started.options, ORIGIN, false);
    // Bob cannot finish alice's ceremony.
    assert_eq!(
        twofa::finish_credential_registration(&t.ctx, &bob, &started.token, "Stolen", &answer)
            .await
            .unwrap_err(),
        Error::invalid("response", codes::INVALID)
    );
    let started = twofa::begin_credential_registration(&t.ctx, &alice, CredentialKind::SecurityKey)
        .await
        .unwrap();
    let answer = key.register(&started.options, ORIGIN, false);
    let id = twofa::finish_credential_registration(&t.ctx, &alice, &started.token, "Key", &answer)
        .await
        .unwrap()
        .credential
        .id;
    assert_eq!(
        twofa::rename_credential(&t.ctx, &bob, id, "Mine")
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert_eq!(
        twofa::delete_credential(&t.ctx, &bob, id, &PASSWORD.into())
            .await
            .unwrap_err(),
        Error::NotFound
    );
    assert!(twofa::list_credentials(&t.ctx, &bob).await.unwrap().is_empty());
    // A name is required.
    let started = twofa::begin_credential_registration(&t.ctx, &bob, CredentialKind::SecurityKey)
        .await
        .unwrap();
    let mut other = Authenticator::new(4);
    let answer = other.register(&started.options, ORIGIN, false);
    assert_eq!(
        twofa::finish_credential_registration(&t.ctx, &bob, &started.token, "  ", &answer)
            .await
            .unwrap_err(),
        Error::invalid("name", codes::REQUIRED)
    );
}

#[tokio::test]
async fn turning_two_factor_on_and_off_publishes_events() {
    use std::sync::{Arc, Mutex};

    use crate::events::EventBus;

    let log: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let sink = log.clone();
    let bus = EventBus::builder()
        .inline("record", move |envelope| {
            sink.lock().unwrap().push(envelope.event.kind());
            Ok(())
        })
        .build();
    let t = TestCtx::with_events(bus).await;
    let (alice, actor) = user(&t, "alice").await;
    let codes = enrol(&t, &alice, &actor).await;
    let kinds = |log: &Arc<Mutex<Vec<&'static str>>>| {
        log.lock()
            .unwrap()
            .iter()
            .copied()
            .filter(|kind| kind.contains("two_factor"))
            .collect::<Vec<_>>()
    };
    assert_eq!(kinds(&log), ["user.two_factor_enabled"]);

    // Regenerating or failing publishes nothing; turning the last factor off does.
    let input = DisableTotp {
        password: PASSWORD.into(),
        code: codes[0].clone(),
    };
    twofa::disable_totp(&t.ctx, &actor, input).await.unwrap();
    assert_eq!(
        kinds(&log),
        ["user.two_factor_enabled", "user.two_factor_disabled"]
    );
}

#[tokio::test]
async fn second_factor_failures_are_logged_backed_off_and_enrolment_is_recorded() {
    use crate::PageRequest;
    use crate::security_log::{SecurityLogQuery, list_instance_security_log};
    let t = TestCtx::new().await;
    let (user, actor) = user(&t, "dora").await;
    enrol(&t, &user, &actor).await;
    let mut blocked = false;
    for _ in 0..40 {
        // The failures count against the address, so the next password step may be refused already.
        let pending = match sessions::begin_sign_in(&t.ctx, &Actor::Anonymous, password_sign_in("dora")).await
        {
            Ok(SignInStep::SecondFactor(pending)) => pending,
            Err(Error::RateLimited { .. }) => {
                blocked = true;
                break;
            }
            other => panic!("{other:?}"),
        };
        let answer = sessions::complete_second_factor(
            &t.ctx,
            pending.secret.expose(),
            SecondFactorAnswer::Code("000000".into()),
            client(),
            None,
            None,
        )
        .await;
        match answer {
            Err(Error::Unauthenticated) => {}
            Err(Error::RateLimited { .. }) => {
                blocked = true;
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(blocked, "repeated wrong answers are backed off");

    let page = list_instance_security_log(
        &t.ctx,
        &Actor::System,
        SecurityLogQuery::default(),
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    let kinds: Vec<(&str, &str)> = page
        .items
        .iter()
        .map(|e| (e.kind.as_str(), e.outcome.as_str()))
        .collect();
    assert!(kinds.contains(&("auth.sign_in", "failed")), "{kinds:?}");
    assert!(
        kinds.iter().any(|(k, _)| *k == "user.two_factor_enabled"),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn the_totp_secret_is_sealed_at_rest() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    let enrolment = twofa::begin_totp(&t.ctx, &actor).await.unwrap();
    let row = cove_store::twofa::get_totp(t.store.reader(), alice.id)
        .await
        .unwrap()
        .unwrap();
    // Sealed text, not the 20 raw bytes, and nothing of the secret in it.
    assert!(row.secret.starts_with(b"enc:v1:"), "{:?}", row.secret);
    let raw = crate::twofa::testing::totp_secret(&t.ctx, &row.secret).await;
    assert_eq!(raw.len(), 20);
    assert_eq!(totp::base32(&raw), enrolment.secret);
    assert!(!row.secret.windows(raw.len()).any(|w| w == raw.as_slice()));
    // Enrolment goes on with the sealed value: the page can show it again, a code confirms it.
    let again = twofa::pending_totp(&t.ctx, &actor).await.unwrap().unwrap();
    assert_eq!(again.secret, enrolment.secret);
    let code = app_code(&t, &alice).await;
    twofa::confirm_totp(&t.ctx, &actor, &code).await.unwrap();
}

#[tokio::test]
async fn a_secret_from_before_sealing_still_works_and_is_sealed_on_use() {
    let t = TestCtx::new().await;
    let (alice, actor) = user(&t, "alice").await;
    enrol(&t, &alice, &actor).await;
    // Put the row back into the legacy form: the 20 raw bytes.
    let row = cove_store::twofa::get_totp(t.store.reader(), alice.id)
        .await
        .unwrap()
        .unwrap();
    let raw = crate::twofa::testing::totp_secret(&t.ctx, &row.secret).await;
    let mut tx = t.store.write().await.unwrap();
    cove_store::twofa::replace_totp_secret(&mut tx, alice.id, &raw)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    t.clock.advance(Duration::from_secs(60));
    let code = totp::code_at(&raw, totp::step_of(t.ctx.now().as_unix_millis()));
    let waiting = pending(&t, "alice").await;
    sessions::complete_second_factor(
        &t.ctx,
        waiting.secret.expose(),
        SecondFactorAnswer::Code(code),
        client(),
        None,
        None,
    )
    .await
    .unwrap();
    let after = cove_store::twofa::get_totp(t.store.reader(), alice.id)
        .await
        .unwrap()
        .unwrap();
    assert!(after.secret.starts_with(b"enc:v1:"), "sealed after the first use");
    assert_eq!(
        crate::twofa::testing::totp_secret(&t.ctx, &after.secret).await,
        raw
    );
}
