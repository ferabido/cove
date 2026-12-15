//! E04.14: reverse-proxy authentication, the rules behind the trusted header.

use super::TestCtx;
use crate::security_log::{self, Outcome, SecurityEntry, SecurityLogQuery};
use crate::sessions;
use crate::users::reverse_proxy::{self, ProxyIdentity, ProxyOptions, ProxyRequest};
use crate::users::{self, CreateUser, RegistrationPolicy, UpdateRegistrationSettings, UserRef, UserState};
use crate::{Actor, Error, PageRequest};

const CREATE: ProxyOptions = ProxyOptions { auto_create: true };

fn options(auto_create: bool) -> ProxyOptions {
    ProxyOptions::new(auto_create)
}

async fn policy(t: &TestCtx, policy: RegistrationPolicy, domains: &[&str]) {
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

async fn create(t: &TestCtx, name: &str) {
    users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: format!("{name}@example.com"),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn log(t: &TestCtx) -> Vec<SecurityEntry> {
    security_log::list_instance_security_log(
        &t.ctx,
        &Actor::System,
        SecurityLogQuery::default(),
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap()
    .items
}

async fn sign_in(t: &TestCtx, name: &str, opts: ProxyOptions) -> Result<Option<sessions::SignedIn>, Error> {
    reverse_proxy::sign_in(
        &t.ctx,
        &ProxyIdentity::new(name),
        opts,
        &ProxyRequest::new(Some("192.0.2.5".parse().unwrap())),
    )
    .await
}

#[tokio::test]
async fn an_existing_user_gets_a_session_and_the_log_says_how() {
    let t = TestCtx::new().await;
    create(&t, "alice").await;
    let signed = sign_in(&t, "Alice", options(false)).await.unwrap().unwrap();
    assert_eq!(signed.user.name, "alice");
    let active = sessions::authenticate_session(&t.ctx, signed.secret.expose())
        .await
        .unwrap();
    assert_eq!(active.actor, signed.actor);
    assert_eq!(signed.session.address.as_deref(), Some("192.0.2.5"));
    let entry = log(&t)
        .await
        .into_iter()
        .find(|e| e.kind == "auth.sign_in")
        .unwrap();
    assert_eq!(entry.details["method"], "reverse_proxy");
    assert_eq!(entry.subject, Some(signed.user.id));
}

#[tokio::test]
async fn a_session_of_the_same_user_is_kept_and_another_one_is_replaced() {
    let t = TestCtx::new().await;
    create(&t, "alice").await;
    create(&t, "bob").await;
    let first = sign_in(&t, "alice", options(false)).await.unwrap().unwrap();
    let again = reverse_proxy::sign_in(
        &t.ctx,
        &ProxyIdentity::new("alice"),
        options(false),
        &ProxyRequest::new(None).session(first.user.id, first.secret.expose().to_owned()),
    )
    .await
    .unwrap();
    assert!(again.is_none(), "no new session for the same user");
    let other = reverse_proxy::sign_in(
        &t.ctx,
        &ProxyIdentity::new("bob"),
        options(false),
        &ProxyRequest::new(None).session(first.user.id, first.secret.expose().to_owned()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(other.user.name, "bob");
    assert_eq!(
        sessions::authenticate_session(&t.ctx, first.secret.expose())
            .await
            .unwrap_err(),
        Error::Unauthenticated,
        "alice's session ended"
    );
}

#[tokio::test]
async fn an_unknown_user_is_not_created_unless_asked_and_the_policy_allows() {
    let t = TestCtx::new().await;
    // Switched off in the options.
    policy(&t, RegistrationPolicy::Open, &[]).await;
    assert_eq!(
        sign_in(&t, "carol", options(false)).await.unwrap_err(),
        Error::Unauthenticated
    );
    // Closed policy beats auto_create.
    policy(&t, RegistrationPolicy::Closed, &[]).await;
    assert_eq!(
        sign_in(&t, "carol", CREATE).await.unwrap_err(),
        Error::Unauthenticated
    );
    assert!(
        users::get_user(&t.ctx, &Actor::System, UserRef::Name("carol".into()))
            .await
            .is_err()
    );
    let reasons: Vec<_> = log(&t)
        .await
        .into_iter()
        .filter(|e| e.kind == "auth.reverse_proxy_refused")
        .map(|e| (e.outcome, e.details["reason"].as_str().unwrap().to_owned()))
        .collect();
    assert!(reasons.contains(&(Outcome::Failed, "unknown_user".into())));
    assert!(reasons.contains(&(Outcome::Failed, "registration_closed".into())));

    policy(&t, RegistrationPolicy::Open, &[]).await;
    let signed = sign_in(&t, "carol", CREATE).await.unwrap().unwrap();
    let private = signed.user.private.as_ref().unwrap();
    assert_eq!(private.state, UserState::Active);
    assert!(!private.is_admin);
    assert_eq!(private.email, "carol@reverse-proxy.invalid");
    let kinds: Vec<_> = log(&t).await.into_iter().map(|e| e.kind).collect();
    assert!(kinds.contains(&"auth.reverse_proxy_account_created".to_owned()));
    assert!(kinds.contains(&"auth.sign_in".to_owned()));
    // The second request finds the account.
    assert!(sign_in(&t, "carol", CREATE).await.unwrap().is_some());
}

#[tokio::test]
async fn the_account_takes_the_email_and_full_name_of_the_headers() {
    let t = TestCtx::new().await;
    policy(&t, RegistrationPolicy::Open, &[]).await;
    let signed = reverse_proxy::sign_in(
        &t.ctx,
        &ProxyIdentity::new("dora")
            .email("dora@corp.example")
            .full_name("Dora D."),
        CREATE,
        &ProxyRequest::new(None),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(signed.user.display_name, "Dora D.");
    assert_eq!(signed.user.private.as_ref().unwrap().email, "dora@corp.example");
}

#[tokio::test]
async fn the_email_domain_allow_list_applies() {
    let t = TestCtx::new().await;
    policy(&t, RegistrationPolicy::Open, &["corp.example"]).await;
    let identity = |email: Option<&str>| {
        let identity = ProxyIdentity::new("erin");
        match email {
            Some(email) => identity.email(email),
            None => identity,
        }
    };
    for email in [Some("erin@other.example"), None] {
        let error = reverse_proxy::sign_in(&t.ctx, &identity(email), CREATE, &ProxyRequest::new(None))
            .await
            .unwrap_err();
        assert_eq!(error, Error::Unauthenticated, "{email:?}");
    }
    assert!(
        reverse_proxy::sign_in(
            &t.ctx,
            &identity(Some("erin@corp.example")),
            CREATE,
            &ProxyRequest::new(None)
        )
        .await
        .unwrap()
        .is_some()
    );
}

#[tokio::test]
async fn the_approval_policy_creates_a_disabled_account_that_is_refused() {
    let t = TestCtx::new().await;
    policy(&t, RegistrationPolicy::Approval, &[]).await;
    assert_eq!(sign_in(&t, "frank", CREATE).await.unwrap_err(), Error::Forbidden);
    let user = users::get_user(&t.ctx, &Actor::System, UserRef::Name("frank".into()))
        .await
        .unwrap();
    assert_eq!(user.private.as_ref().unwrap().state, UserState::Disabled);
    assert!(
        users::is_pending_approval(&t.ctx, &Actor::System, "frank".into())
            .await
            .unwrap()
    );
    // Still refused on the next request, and after approval it works.
    assert_eq!(sign_in(&t, "frank", CREATE).await.unwrap_err(), Error::Forbidden);
    users::approve_user(&t.ctx, &Actor::System, "frank".into())
        .await
        .unwrap();
    assert!(sign_in(&t, "frank", CREATE).await.unwrap().is_some());
}

#[tokio::test]
async fn a_disabled_user_is_refused_and_unusable_names_never_reach_the_database() {
    let t = TestCtx::new().await;
    policy(&t, RegistrationPolicy::Open, &[]).await;
    create(&t, "gina").await;
    users::disable_user(&t.ctx, &Actor::System, "gina".into())
        .await
        .unwrap();
    assert_eq!(sign_in(&t, "gina", CREATE).await.unwrap_err(), Error::Forbidden);
    let entry = log(&t)
        .await
        .into_iter()
        .find(|e| e.kind == "auth.reverse_proxy_refused" && e.details["reason"] == "disabled")
        .unwrap();
    assert!(entry.subject.is_some());
    for name in ["", "a b", "../x", "admin\n", "api"] {
        assert_eq!(
            sign_in(&t, name, CREATE).await.unwrap_err(),
            Error::Unauthenticated,
            "{name:?}"
        );
    }
}
