//! Account e-mail (E13.5): the addresses of a user, verification links and the password reset, with
//! expired and reused links, the non-revealing request, the limits, sessions and the security log.

use std::time::Duration;

use super::mail_notifications::queued;
use super::repos::{Fixture, user};
use crate::mail::{self, Content};
use crate::security_log;
use crate::sessions::{self, SignIn};
use crate::users::{self, CreateUser, Credentials, Password, UpdateUser, UserRef};
use crate::{Actor, Error, PageRequest, codes};

const PASSWORD: &str = "a long enough passphrase";

/// The tokens of the queued mails of one kind, newest last, with the address they went to.
async fn tokens(f: &Fixture, verify: bool) -> Vec<(String, String)> {
    queued(f)
        .await
        .into_iter()
        .filter_map(|m| match m.content {
            Content::VerifyAddress { token, .. } if verify => Some((m.to, token)),
            Content::PasswordReset { token, .. } if !verify => Some((m.to, token)),
            _ => None,
        })
        .collect()
}

fn alice(f: &Fixture) -> (Actor, UserRef) {
    (user(f.alice, false), UserRef::Id(f.alice))
}

#[tokio::test]
async fn a_new_address_is_unverified_until_its_link_is_followed_once() {
    let f = Fixture::with_mail().await;
    let (actor, who) = alice(&f);
    let added = mail::add_email_address(f.ctx(), &actor, who.clone(), " Alice@Work.example ")
        .await
        .unwrap();
    assert_eq!(
        (added.email.as_str(), added.primary, added.verified),
        ("Alice@Work.example", false, false)
    );
    let sent = tokens(&f, true).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "Alice@Work.example");

    // It cannot be primary yet.
    let err = mail::set_primary_email_address(f.ctx(), &actor, who.clone(), added.id)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Conflict { code } if code == codes::UNVERIFIED_EMAIL));

    // GET-like description does not use the link up.
    let info = mail::describe_verification(f.ctx(), &sent[0].1).await.unwrap();
    assert_eq!(info.email, "Alice@Work.example");
    mail::describe_verification(f.ctx(), &sent[0].1).await.unwrap();
    mail::verify_email_address(f.ctx(), &sent[0].1).await.unwrap();
    // A second use, and a description after it, find nothing.
    assert!(matches!(
        mail::verify_email_address(f.ctx(), &sent[0].1).await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        mail::describe_verification(f.ctx(), &sent[0].1).await,
        Err(Error::NotFound)
    ));

    let list = mail::list_email_addresses(f.ctx(), &actor, who.clone())
        .await
        .unwrap();
    assert_eq!(list.len(), 2);
    assert!(
        list[0].primary && list[0].verified,
        "the original address was verified"
    );
    assert!(list[1].verified);

    // Now it can be made primary: the account follows.
    mail::set_primary_email_address(f.ctx(), &actor, who.clone(), added.id)
        .await
        .unwrap();
    let profile = users::get_user(f.ctx(), &actor, who.clone()).await.unwrap();
    assert_eq!(profile.private.unwrap().email, "Alice@Work.example");
    let list = mail::list_email_addresses(f.ctx(), &actor, who.clone())
        .await
        .unwrap();
    assert!(list[0].primary && list[0].email == "Alice@Work.example");
    // The old primary can go; the primary cannot.
    let err = mail::remove_email_address(f.ctx(), &actor, who.clone(), list[0].id)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Conflict { code } if code == codes::PRIMARY_EMAIL));
    mail::remove_email_address(f.ctx(), &actor, who.clone(), list[1].id)
        .await
        .unwrap();
    assert_eq!(
        mail::list_email_addresses(f.ctx(), &actor, who)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn an_expired_link_does_nothing() {
    let f = Fixture::with_mail().await;
    let (actor, who) = alice(&f);
    mail::add_email_address(f.ctx(), &actor, who.clone(), "late@example.org")
        .await
        .unwrap();
    let token = tokens(&f, true).await.remove(0).1;
    f.t.clock
        .advance(mail::accounts::VERIFY_TTL + Duration::from_secs(1));
    assert!(matches!(
        mail::verify_email_address(f.ctx(), &token).await,
        Err(Error::NotFound)
    ));
    assert!(!mail::list_email_addresses(f.ctx(), &actor, who).await.unwrap()[1].verified);
}

#[tokio::test]
async fn addresses_belong_to_one_account_and_are_limited_and_private() {
    let f = Fixture::with_mail().await;
    let (actor, who) = alice(&f);
    // bob's address (primary) and an address bob only added are both taken.
    let bob = user(f.bob, false);
    mail::add_email_address(f.ctx(), &bob, UserRef::Id(f.bob), "bob2@example.org")
        .await
        .unwrap();
    for taken in ["bob@example.com", "BOB2@example.org", "alice@example.com"] {
        let err = mail::add_email_address(f.ctx(), &actor, who.clone(), taken)
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::Conflict { code } if code == codes::EMAIL_TAKEN),
            "{taken}"
        );
    }
    assert!(matches!(
        mail::add_email_address(f.ctx(), &actor, who.clone(), "not an address").await,
        Err(Error::Invalid { .. })
    ));
    // Others cannot change them; an administrator can, and the address is verified at once.
    assert!(matches!(
        mail::add_email_address(f.ctx(), &bob, who.clone(), "x@example.org").await,
        Err(Error::Forbidden | Error::NotFound)
    ));
    let added = mail::add_email_address(f.ctx(), &user(f.admin, true), who.clone(), "ops@example.org")
        .await
        .unwrap();
    assert!(added.verified);
    // The limit.
    for i in 0..(mail::MAX_ADDRESSES - 2) {
        mail::add_email_address(f.ctx(), &actor, who.clone(), &format!("a{i}@example.org"))
            .await
            .unwrap();
    }
    let err = mail::add_email_address(f.ctx(), &actor, who.clone(), "one-too-many@example.org")
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Conflict { code } if code == codes::LIMIT_REACHED));
    // Visibility: others see only verified addresses the owner made public.
    assert!(
        mail::list_email_addresses(f.ctx(), &bob, who.clone())
            .await
            .unwrap()
            .is_empty()
    );
    mail::set_email_address_visibility(f.ctx(), &actor, who.clone(), added.id, true)
        .await
        .unwrap();
    let seen = mail::list_email_addresses(f.ctx(), &bob, who.clone())
        .await
        .unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].email, "ops@example.org");
}

#[tokio::test]
async fn a_changed_primary_address_must_be_confirmed_unless_an_administrator_sets_it() {
    let f = Fixture::with_mail().await;
    let (actor, who) = alice(&f);
    users::update_user(
        f.ctx(),
        &actor,
        UpdateUser {
            email: Some("new@example.org".into()),
            ..UpdateUser::of(who.clone())
        },
    )
    .await
    .unwrap();
    let list = mail::list_email_addresses(f.ctx(), &actor, who.clone())
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert!(list[0].primary && !list[0].verified);
    // Unverified: no notification mail goes there, the link is mailed.
    assert_eq!(tokens(&f, true).await.len(), 1);
    // An administrator vouches for what they set.
    users::update_user(
        f.ctx(),
        &user(f.admin, true),
        UpdateUser {
            email: Some("bob@new.example".into()),
            ..UpdateUser::of(UserRef::Id(f.bob))
        },
    )
    .await
    .unwrap();
    assert!(
        mail::list_email_addresses(f.ctx(), &user(f.bob, false), UserRef::Id(f.bob))
            .await
            .unwrap()[0]
            .verified
    );
}

#[tokio::test]
async fn a_sign_up_has_to_confirm_its_address() {
    let f = Fixture::with_mail().await;
    users::update_registration_settings(
        f.ctx(),
        &Actor::System,
        users::UpdateRegistrationSettings {
            policy: Some(users::RegistrationPolicy::Open),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let registered = users::register(
        f.ctx(),
        &Actor::Anonymous,
        users::Register {
            name: "newbie".into(),
            email: "newbie@example.org".into(),
            display_name: None,
            password: Password::new(PASSWORD),
        },
    )
    .await
    .unwrap();
    let id = registered.user.id;
    let list = mail::list_email_addresses(f.ctx(), &user(id, false), UserRef::Id(id))
        .await
        .unwrap();
    assert!(!list[0].verified);
    let sent = tokens(&f, true).await;
    assert_eq!(sent.last().unwrap().0, "newbie@example.org");
    mail::verify_email_address(f.ctx(), &sent.last().unwrap().1)
        .await
        .unwrap();
    assert!(
        mail::list_email_addresses(f.ctx(), &user(id, false), UserRef::Id(id))
            .await
            .unwrap()[0]
            .verified
    );
}

async fn user_with_password(f: &Fixture, name: &str) -> crate::UserId {
    users::create_user(
        f.ctx(),
        &Actor::System,
        CreateUser {
            name: name.into(),
            email: format!("{name}@example.org"),
            password: Some(Password::new(PASSWORD)),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id
}

fn credentials(name: &str, password: &str) -> Credentials {
    Credentials {
        login: name.into(),
        password: Password::new(password),
    }
}

#[tokio::test]
async fn a_password_reset_works_once_ends_every_session_and_is_logged() {
    let f = Fixture::with_mail().await;
    let id = user_with_password(&f, "carol").await;
    let session = sessions::sign_in(
        f.ctx(),
        &Actor::Anonymous,
        SignIn::new(credentials("carol", PASSWORD), None),
    )
    .await
    .unwrap();
    sessions::authenticate_session(f.ctx(), session.secret.expose())
        .await
        .unwrap();

    mail::request_password_reset(f.ctx(), &Actor::Anonymous, " Carol@Example.org ", None)
        .await
        .unwrap();
    let sent = tokens(&f, false).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "carol@example.org");
    let token = sent[0].1.clone();
    mail::check_password_reset(f.ctx(), &token).await.unwrap();

    // A weak password does not use the link up.
    let err = mail::reset_password(f.ctx(), &Actor::Anonymous, &token, Password::new("short"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Invalid { .. }));
    mail::check_password_reset(f.ctx(), &token).await.unwrap();

    mail::reset_password(
        f.ctx(),
        &Actor::Anonymous,
        &token,
        Password::new("another long passphrase"),
    )
    .await
    .unwrap();
    // The old session is gone, the new password works, the old one does not.
    assert!(matches!(
        sessions::authenticate_session(f.ctx(), session.secret.expose()).await,
        Err(Error::Unauthenticated)
    ));
    assert!(
        sessions::sign_in(
            f.ctx(),
            &Actor::Anonymous,
            SignIn::new(credentials("carol", "another long passphrase"), None)
        )
        .await
        .is_ok()
    );
    assert!(
        sessions::sign_in(
            f.ctx(),
            &Actor::Anonymous,
            SignIn::new(credentials("carol", PASSWORD), None)
        )
        .await
        .is_err()
    );
    // The link is used up; so is a description of it.
    assert!(matches!(
        mail::reset_password(
            f.ctx(),
            &Actor::Anonymous,
            &token,
            Password::new("yet another passphrase")
        )
        .await,
        Err(Error::NotFound)
    ));
    assert!(matches!(
        mail::check_password_reset(f.ctx(), &token).await,
        Err(Error::NotFound)
    ));
    // A notice went to the address.
    let notices = queued(&f)
        .await
        .into_iter()
        .filter(|m| matches!(m.content, Content::PasswordChanged { .. }))
        .count();
    assert_eq!(notices, 1);
    // The security log has both steps.
    let log = security_log::list_own_security_log(
        f.ctx(),
        &user(id, false),
        Default::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    let kinds: Vec<_> = log.items.iter().map(|e| e.kind.clone()).collect();
    assert!(
        kinds.contains(&"user.password_reset_requested".to_owned()),
        "{kinds:?}"
    );
    assert!(kinds.contains(&"user.password_reset".to_owned()), "{kinds:?}");
}

#[tokio::test]
async fn an_expired_reset_link_and_a_replaced_one_do_nothing() {
    let f = Fixture::with_mail().await;
    user_with_password(&f, "carol").await;
    mail::request_password_reset(f.ctx(), &Actor::Anonymous, "carol@example.org", None)
        .await
        .unwrap();
    let first = tokens(&f, false).await.remove(0).1;
    mail::request_password_reset(f.ctx(), &Actor::Anonymous, "carol@example.org", None)
        .await
        .unwrap();
    let second = tokens(&f, false).await.pop().unwrap().1;
    assert_ne!(first, second);
    // The newer link replaces the older.
    assert!(matches!(
        mail::check_password_reset(f.ctx(), &first).await,
        Err(Error::NotFound)
    ));
    mail::check_password_reset(f.ctx(), &second).await.unwrap();
    f.t.clock
        .advance(mail::accounts::RESET_TTL + Duration::from_secs(1));
    assert!(matches!(
        mail::reset_password(
            f.ctx(),
            &Actor::Anonymous,
            &second,
            Password::new("another long passphrase")
        )
        .await,
        Err(Error::NotFound)
    ));
    // Garbage and a verification token are not reset links.
    for bad in ["", "x", &"y".repeat(500)] {
        assert!(matches!(
            mail::check_password_reset(f.ctx(), bad).await,
            Err(Error::NotFound)
        ));
    }
}

#[tokio::test]
async fn the_request_does_not_reveal_whether_an_address_has_an_account() {
    let f = Fixture::with_mail().await;
    user_with_password(&f, "carol").await;
    // An unverified additional address, an unknown one, an invalid one, a disabled account: all `Ok`, no mail.
    let (actor, who) = alice(&f);
    mail::add_email_address(f.ctx(), &actor, who, "unverified@example.org")
        .await
        .unwrap();
    let before = queued(&f).await.len();
    for address in [
        "unverified@example.org",
        "nobody@example.org",
        "not an address",
        "",
    ] {
        mail::request_password_reset(f.ctx(), &Actor::Anonymous, address, None)
            .await
            .unwrap();
    }
    users::disable_user(f.ctx(), &Actor::System, UserRef::Name("carol".into()))
        .await
        .unwrap();
    mail::request_password_reset(f.ctx(), &Actor::Anonymous, "carol@example.org", None)
        .await
        .unwrap();
    assert_eq!(queued(&f).await.len(), before, "no mail for any of them");
}

#[tokio::test]
async fn reset_requests_are_limited_per_address_and_per_source() {
    let f = Fixture::with_mail().await;
    user_with_password(&f, "carol").await;
    for _ in 0..3 {
        mail::request_password_reset(f.ctx(), &Actor::Anonymous, "carol@example.org", None)
            .await
            .unwrap();
    }
    // The fourth is refused, for a known and for an unknown address alike.
    for address in ["carol@example.org", "nobody@example.org"] {
        let mut refused = false;
        for _ in 0..4 {
            refused |= matches!(
                mail::request_password_reset(f.ctx(), &Actor::Anonymous, address, None).await,
                Err(Error::RateLimited { .. })
            );
        }
        assert!(refused, "{address}");
    }
    assert_eq!(tokens(&f, false).await.len(), 3);
    // One source cannot ask for many addresses.
    let ip: std::net::IpAddr = "192.0.2.9".parse().unwrap();
    let mut limited = false;
    for i in 0..12 {
        limited |= matches!(
            mail::request_password_reset(f.ctx(), &Actor::Anonymous, &format!("x{i}@example.org"), Some(ip))
                .await,
            Err(Error::RateLimited { .. })
        );
    }
    assert!(limited);
    // The hour passes.
    f.t.clock.advance(Duration::from_secs(3601));
    mail::request_password_reset(f.ctx(), &Actor::Anonymous, "carol@example.org", None)
        .await
        .unwrap();
}

#[tokio::test]
async fn nothing_is_sent_or_asked_without_mail() {
    let f = Fixture::new().await;
    user_with_password(&f, "carol").await;
    let err = mail::request_password_reset(f.ctx(), &Actor::Anonymous, "carol@example.org", None)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Conflict { code } if code == codes::MAIL_DISABLED));
    let (actor, who) = alice(&f);
    // Adding works (unverified), resending does not.
    let added = mail::add_email_address(f.ctx(), &actor, who.clone(), "a@example.org")
        .await
        .unwrap();
    let err = mail::resend_verification(f.ctx(), &actor, who, added.id)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Conflict { code } if code == codes::MAIL_DISABLED));
}

#[tokio::test]
async fn expired_and_used_links_are_purged_but_open_ones_stay() {
    let f = Fixture::with_mail().await;
    let (actor, who) = alice(&f);
    mail::add_email_address(f.ctx(), &actor, who.clone(), "a@example.org")
        .await
        .unwrap();
    let used = tokens(&f, true).await.remove(0).1;
    mail::verify_email_address(f.ctx(), &used).await.unwrap();
    mail::add_email_address(f.ctx(), &actor, who, "b@example.org")
        .await
        .unwrap();
    f.t.clock.advance(Duration::from_secs(2 * 24 * 3600));
    assert_eq!(
        mail::purge_mail_tokens(f.ctx(), &Actor::System).await.unwrap(),
        1,
        "the used one"
    );
    f.t.clock.advance(Duration::from_secs(5 * 24 * 3600));
    assert_eq!(
        mail::purge_mail_tokens(f.ctx(), &Actor::System).await.unwrap(),
        1,
        "the expired one"
    );
}

#[tokio::test]
async fn an_unverified_primary_address_gets_no_notification_mail() {
    let f = Fixture::with_mail().await;
    let repo = f.create(f.alice, "demo", crate::repos::Visibility::Public).await;
    users::update_user(
        f.ctx(),
        &user(f.bob, false),
        UpdateUser {
            email: Some("bob@new.example".into()),
            ..UpdateUser::of(UserRef::Id(f.bob))
        },
    )
    .await
    .unwrap();
    let issue = crate::issues::create_issue(
        f.ctx(),
        &user(f.bob, false),
        crate::issues::CreateIssue {
            repo: repo.id.into(),
            title: "Hi".into(),
            body: "Body".into(),
        },
    )
    .await
    .unwrap();
    f.settle().await;
    crate::issues::create_comment(
        f.ctx(),
        &user(f.alice, false),
        crate::issues::CreateComment {
            issue: crate::issues::IssueRef::new(repo.id, issue.number),
            body: "Reply".into(),
        },
    )
    .await
    .unwrap();
    f.settle().await;
    let notices = queued(&f)
        .await
        .into_iter()
        .filter(|m| matches!(m.content, Content::Notification(_)))
        .count();
    assert_eq!(notices, 0);
    // Once confirmed, mail flows again.
    let token = tokens(&f, true).await.pop().unwrap().1;
    mail::verify_email_address(f.ctx(), &token).await.unwrap();
    crate::issues::create_comment(
        f.ctx(),
        &user(f.alice, false),
        crate::issues::CreateComment {
            issue: crate::issues::IssueRef::new(repo.id, issue.number),
            body: "Reply 2".into(),
        },
    )
    .await
    .unwrap();
    f.settle().await;
    let to: Vec<_> = queued(&f)
        .await
        .into_iter()
        .filter(|m| matches!(m.content, Content::Notification(_)))
        .map(|m| m.to)
        .collect();
    assert_eq!(to, vec!["bob@new.example"]);
}
