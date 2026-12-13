//! Registration and the sign-up policy (E04.6).

use super::TestCtx;
use crate::users::{
    self, CreateUser, Credentials, Password, Register, RegistrationPolicy, UpdateRegistrationSettings,
    UserRef, UserState,
};
use crate::{Actor, Error, UserActor, codes};

const PASSWORD: &str = "a long enough passphrase";

fn register(name: &str, domain: &str) -> Register {
    Register {
        name: name.to_owned(),
        email: format!("{name}@{domain}"),
        display_name: None,
        password: Password::new(PASSWORD),
    }
}

async fn set_policy(t: &TestCtx, policy: RegistrationPolicy, domains: &[&str]) {
    users::update_registration_settings(
        &t.ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: Some(policy),
            email_domains: Some(domains.iter().map(|d| (*d).to_owned()).collect()),
        },
    )
    .await
    .unwrap();
}

async fn admin(t: &TestCtx) -> Actor {
    let user = users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.com".into(),
            is_admin: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    Actor::User(UserActor::new(user.id, true))
}

async fn can_sign_in(t: &TestCtx, login: &str) -> Result<(), Error> {
    users::authenticate(
        &t.ctx,
        &Actor::Anonymous,
        Credentials {
            login: login.to_owned(),
            password: Password::new(PASSWORD),
        },
    )
    .await
    .map(|_| ())
}

#[tokio::test]
async fn the_default_policy_is_closed() {
    let t = TestCtx::new().await;
    assert_eq!(users::registration_policy(&t.ctx), RegistrationPolicy::Closed);
    let error = users::register(&t.ctx, &Actor::Anonymous, register("alice", "example.com"))
        .await
        .unwrap_err();
    assert_eq!(error, Error::Forbidden);
    assert!(
        users::list_users(&t.ctx, &Actor::System, Default::default(), Default::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );
}

#[tokio::test]
async fn an_open_policy_creates_active_accounts_that_are_never_administrators() {
    let t = TestCtx::new().await;
    set_policy(&t, RegistrationPolicy::Open, &[]).await;
    let done = users::register(&t.ctx, &Actor::Anonymous, register("alice", "example.com"))
        .await
        .unwrap();
    assert!(!done.pending_approval);
    let private = done.user.private.as_ref().unwrap();
    assert_eq!(private.state, UserState::Active);
    assert!(!private.is_admin);
    can_sign_in(&t, "alice").await.unwrap();
}

#[tokio::test]
async fn the_approval_policy_holds_accounts_until_an_administrator_approves() {
    let t = TestCtx::new().await;
    let admin = admin(&t).await;
    set_policy(&t, RegistrationPolicy::Approval, &[]).await;
    let done = users::register(&t.ctx, &Actor::Anonymous, register("bob", "example.com"))
        .await
        .unwrap();
    assert!(done.pending_approval);
    assert_eq!(done.user.private.as_ref().unwrap().state, UserState::Disabled);
    assert_eq!(can_sign_in(&t, "bob").await, Err(Error::Forbidden));
    let pending = users::list_pending_users(&t.ctx, &admin).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert!(
        users::is_pending_approval(&t.ctx, &admin, "bob".into())
            .await
            .unwrap()
    );

    // Only administrators approve.
    let own = Actor::User(UserActor::new(done.user.id, false));
    assert_eq!(
        users::approve_user(&t.ctx, &own, "bob".into()).await.unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        users::approve_user(&t.ctx, &Actor::Anonymous, "bob".into())
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    let approved = users::approve_user(&t.ctx, &admin, UserRef::Name("bob".into()))
        .await
        .unwrap();
    assert_eq!(approved.private.unwrap().state, UserState::Active);
    can_sign_in(&t, "bob").await.unwrap();
    assert!(
        users::list_pending_users(&t.ctx, &admin)
            .await
            .unwrap()
            .is_empty()
    );
    // Approving again changes nothing.
    users::approve_user(&t.ctx, &admin, "bob".into()).await.unwrap();
}

#[tokio::test]
async fn enabling_a_pending_account_approves_it() {
    let t = TestCtx::new().await;
    let admin = admin(&t).await;
    set_policy(&t, RegistrationPolicy::Approval, &[]).await;
    users::register(&t.ctx, &Actor::Anonymous, register("carol", "example.com"))
        .await
        .unwrap();
    users::enable_user(&t.ctx, &admin, "carol".into()).await.unwrap();
    assert!(
        users::list_pending_users(&t.ctx, &admin)
            .await
            .unwrap()
            .is_empty()
    );
    can_sign_in(&t, "carol").await.unwrap();
}

#[tokio::test]
async fn the_allow_list_limits_the_e_mail_domains_of_open_and_approval_sign_ups() {
    let t = TestCtx::new().await;
    for policy in [RegistrationPolicy::Open, RegistrationPolicy::Approval] {
        set_policy(&t, policy, &["Example.org", "corp.example"]).await;
        let settings = users::get_registration_settings(&t.ctx, &Actor::System)
            .await
            .unwrap();
        assert_eq!(settings.email_domains, ["corp.example", "example.org"]);

        let refused = users::register(&t.ctx, &Actor::Anonymous, register("dave", "gmail.com"))
            .await
            .unwrap_err();
        assert_eq!(refused, Error::invalid("email", codes::NOT_ALLOWED));
        // All field errors at once, the domain among them.
        let Error::Invalid { fields } = users::register(
            &t.ctx,
            &Actor::Anonymous,
            Register {
                name: "-".into(),
                ..register("ok", "gmail.com")
            },
        )
        .await
        .unwrap_err() else {
            panic!("expected Invalid");
        };
        assert!(fields.iter().any(|f| f.field == "name"));
        assert!(
            fields
                .iter()
                .any(|f| f.field == "email" && f.code == codes::NOT_ALLOWED)
        );

        let name = format!("ok-{}", policy.as_str());
        users::register(&t.ctx, &Actor::Anonymous, register(&name, "EXAMPLE.org"))
            .await
            .unwrap();
    }
    // An empty list allows every domain again.
    set_policy(&t, RegistrationPolicy::Open, &[]).await;
    users::register(&t.ctx, &Actor::Anonymous, register("erin", "gmail.com"))
        .await
        .unwrap();
}

#[tokio::test]
async fn names_and_addresses_stay_unique_and_the_settings_belong_to_administrators() {
    let t = TestCtx::new().await;
    set_policy(&t, RegistrationPolicy::Open, &[]).await;
    users::register(&t.ctx, &Actor::Anonymous, register("frank", "example.com"))
        .await
        .unwrap();
    let again = users::register(&t.ctx, &Actor::Anonymous, register("Frank", "example.org"))
        .await
        .unwrap_err();
    assert_eq!(again, Error::conflict(codes::NAME_TAKEN));
    assert_eq!(users::registration_policy(&t.ctx), RegistrationPolicy::Open);

    let plain = Actor::User(UserActor::new(crate::UserId::new(1), false));
    assert_eq!(
        users::get_registration_settings(&t.ctx, &plain)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    let bad = users::update_registration_settings(
        &t.ctx,
        &Actor::System,
        UpdateRegistrationSettings {
            policy: None,
            email_domains: Some(vec!["not a domain".into()]),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(bad, Error::invalid("email_domains", codes::INVALID));
}
