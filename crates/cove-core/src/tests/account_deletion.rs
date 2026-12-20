//! Account deletion and data export (E04.11): what blocks a deletion, the grace period, cancelling, the
//! purge job, the ghost author of what stays, and the content of the export.

use std::time::Duration;

use super::T0;
use super::repos::{Fixture, user};
use super::repos_access::make_user;
use crate::events::Event;
use crate::issues::{self, CreateComment, CreateIssue, IssueRef};
use crate::orgs::{self, CreateOrganization};
use crate::repos::{RepoRef, Visibility};
use crate::sessions::{self, SignIn};
use crate::tokens::{self, CreateToken};
use crate::users::{
    self, CreateUser, Credentials, Password, RequestAccountDeletion, UserRef, account_deletion_blockers,
    cancel_account_deletion, export_account, purge_deleted_accounts, request_account_deletion,
};
use crate::{Actor, Error, Scopes, UserId, codes};

const PASSWORD: &str = "a long test passphrase";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A user with a password.
async fn carol(f: &Fixture) -> UserId {
    let input = CreateUser {
        name: "carol".into(),
        email: "carol@example.com".into(),
        password: Some(Password::new(PASSWORD)),
        ..Default::default()
    };
    users::create_user(f.ctx(), &Actor::System, input)
        .await
        .unwrap()
        .id
}

fn ask(name: &str) -> RequestAccountDeletion {
    RequestAccountDeletion::new(UserRef::Name(name.to_owned()), name).password(Some(Password::new(PASSWORD)))
}

async fn sign_in(f: &Fixture, login: &str, password: &str) -> Result<sessions::SignedIn, Error> {
    let credentials = Credentials {
        login: login.to_owned(),
        password: Password::new(password),
    };
    sessions::sign_in(f.ctx(), &Actor::Anonymous, SignIn::new(credentials, None)).await
}

#[tokio::test]
async fn owning_repositories_blocks_the_deletion_until_they_are_gone() {
    let f = Fixture::new().await;
    f.create(f.alice, "mine", Visibility::Public).await;
    f.create(f.alice, "other", Visibility::Private).await;
    let alice = user(f.alice, false);
    let who = RequestAccountDeletion::new(UserRef::Name("alice".into()), "Alice");

    let blockers = account_deletion_blockers(f.ctx(), &alice, UserRef::Name("alice".into()))
        .await
        .unwrap();
    assert_eq!(
        blockers
            .repositories
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["mine", "other"]
    );
    assert_eq!(
        request_account_deletion(f.ctx(), &alice, who.clone()).await,
        Err(Error::conflict(codes::OWNS_REPOSITORIES))
    );
    // Nothing happened: the account is active and nothing is pending.
    assert_eq!(
        users::account_deletion_status(f.ctx(), &alice, UserRef::Name("alice".into()))
            .await
            .unwrap(),
        None
    );
    // Someone else's blockers are nobody's business.
    assert_eq!(
        account_deletion_blockers(f.ctx(), &user(f.bob, false), UserRef::Name("alice".into())).await,
        Err(Error::Forbidden)
    );

    for name in ["mine", "other"] {
        let repo = RepoRef::Name {
            owner: "alice".into(),
            name: name.into(),
        };
        crate::repos::delete_repository(f.ctx(), &alice, repo)
            .await
            .unwrap();
    }
    assert!(request_account_deletion(f.ctx(), &alice, who).await.is_ok());
}

#[tokio::test]
async fn the_only_owner_of_an_organization_cannot_delete_the_account() {
    let f = Fixture::new().await;
    let bob = user(f.bob, false);
    let org = orgs::create_organization(
        f.ctx(),
        &bob,
        CreateOrganization {
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let who = RequestAccountDeletion::new(UserRef::Name("bob".into()), "bob");

    let blockers = account_deletion_blockers(f.ctx(), &bob, UserRef::Name("bob".into()))
        .await
        .unwrap();
    assert_eq!(blockers.organizations.len(), 1);
    assert_eq!(blockers.organizations[0].name, "acme");
    assert_eq!(
        request_account_deletion(f.ctx(), &bob, who.clone()).await,
        Err(Error::conflict(codes::LAST_OWNER))
    );

    // With a second owner the deletion goes through.
    let mut tx = f.t.store.write().await.unwrap();
    cove_store::orgs::add_owner(&mut tx, org.id, f.alice, T0)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(request_account_deletion(f.ctx(), &bob, who).await.is_ok());
}

#[tokio::test]
async fn the_request_needs_the_name_and_the_password_of_the_user() {
    let f = Fixture::new().await;
    carol(&f).await;
    let signed = sign_in(&f, "carol", PASSWORD).await.unwrap();
    let wrong_name =
        RequestAccountDeletion::new(UserRef::Name("carol".into()), "someone").password(Some(PASSWORD.into()));
    assert_eq!(
        request_account_deletion(f.ctx(), &signed.actor, wrong_name).await,
        Err(Error::invalid("confirm", codes::INCORRECT))
    );
    let no_password = RequestAccountDeletion::new(UserRef::Name("carol".into()), "carol");
    assert_eq!(
        request_account_deletion(f.ctx(), &signed.actor, no_password).await,
        Err(Error::invalid("password", codes::REQUIRED))
    );
    let wrong_password =
        RequestAccountDeletion::new(UserRef::Name("carol".into()), "carol").password(Some("nope".into()));
    assert_eq!(
        request_account_deletion(f.ctx(), &signed.actor, wrong_password).await,
        Err(Error::invalid("password", codes::INCORRECT))
    );
    // Not someone else's account.
    assert_eq!(
        request_account_deletion(f.ctx(), &user(f.bob, false), ask("carol")).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        request_account_deletion(f.ctx(), &Actor::Anonymous, ask("carol")).await,
        Err(Error::Unauthenticated)
    );
}

#[tokio::test]
async fn the_account_is_disabled_during_the_grace_period_and_deleted_after_it() {
    let f = Fixture::new().await;
    let id = carol(&f).await;
    let signed = sign_in(&f, "carol", PASSWORD).await.unwrap();
    let other_session = sign_in(&f, "carol", PASSWORD).await.unwrap();
    f.take_events();

    let scheduled = request_account_deletion(f.ctx(), &signed.actor, ask("carol"))
        .await
        .unwrap();
    assert_eq!(scheduled.due_at, T0.checked_add(7 * DAY).unwrap());
    assert!(matches!(
        &f.take_events()[..],
        [envelope] if matches!(&envelope.event, Event::AccountDeletionRequested(e) if e.user == id && e.due_at == Some(scheduled.due_at))
    ));
    // Disabled: the sessions ended, and a token would not work either.
    for s in [&signed, &other_session] {
        assert_eq!(
            sessions::authenticate_session(f.ctx(), s.secret.expose()).await,
            Err(Error::Unauthenticated)
        );
    }
    // A second request changes nothing.
    assert_eq!(
        request_account_deletion(f.ctx(), &Actor::System, ask("carol"))
            .await
            .unwrap(),
        scheduled
    );

    // Before the grace period has passed nothing is deleted.
    assert_eq!(
        purge_deleted_accounts(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .purged,
        []
    );
    f.t.clock.advance(7 * DAY - Duration::from_secs(1));
    assert_eq!(
        purge_deleted_accounts(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .purged,
        []
    );
    assert!(
        users::get_user(f.ctx(), &Actor::System, UserRef::Id(id))
            .await
            .is_ok()
    );

    // The job is for the server only.
    assert_eq!(
        purge_deleted_accounts(f.ctx(), &user(f.alice, false)).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        purge_deleted_accounts(f.ctx(), &Actor::Anonymous).await,
        Err(Error::Unauthenticated)
    );

    f.t.clock.advance(Duration::from_secs(1));
    f.take_events();
    let report = purge_deleted_accounts(f.ctx(), &Actor::System).await.unwrap();
    assert_eq!(report.purged, [id]);
    assert!(matches!(
        &f.take_events()[..],
        [envelope] if matches!(&envelope.event, Event::AccountDeleted(e) if e.user == id && e.name == "carol")
    ));
    assert_eq!(
        users::get_user(f.ctx(), &Actor::System, UserRef::Id(id)).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        sign_in(&f, "carol", PASSWORD).await.unwrap_err(),
        Error::Unauthenticated
    );
    // The name is free again.
    carol(&f).await;
}

#[tokio::test]
async fn signing_in_or_an_administrator_cancels_the_deletion() {
    let f = Fixture::new().await;
    let id = carol(&f).await;
    let signed = sign_in(&f, "carol", PASSWORD).await.unwrap();
    request_account_deletion(f.ctx(), &signed.actor, ask("carol"))
        .await
        .unwrap();

    // The wrong password does not cancel anything.
    assert_eq!(
        sign_in(&f, "carol", "wrong").await.unwrap_err(),
        Error::Unauthenticated
    );
    f.take_events();
    sign_in(&f, "carol", PASSWORD).await.unwrap();
    assert!(matches!(
        &f.take_events()[0].event,
        Event::AccountDeletionCancelled(e) if e.user == id
    ));
    f.t.clock.advance(30 * DAY);
    assert!(
        purge_deleted_accounts(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .purged
            .is_empty()
    );
    assert_eq!(
        users::account_deletion_status(f.ctx(), &Actor::System, UserRef::Id(id))
            .await
            .unwrap(),
        None
    );

    // An administrator cancels too; users cannot cancel for others.
    request_account_deletion(f.ctx(), &Actor::System, ask("carol"))
        .await
        .unwrap();
    assert_eq!(
        cancel_account_deletion(f.ctx(), &user(f.bob, false), UserRef::Id(id)).await,
        Err(Error::Forbidden)
    );
    cancel_account_deletion(f.ctx(), &user(f.admin, true), UserRef::Id(id))
        .await
        .unwrap();
    assert!(sign_in(&f, "carol", PASSWORD).await.is_ok());
    f.t.clock.advance(30 * DAY);
    assert!(
        purge_deleted_accounts(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .purged
            .is_empty()
    );

    // Enabling the account cancels as well.
    request_account_deletion(f.ctx(), &Actor::System, ask("carol"))
        .await
        .unwrap();
    users::enable_user(f.ctx(), &Actor::System, UserRef::Id(id))
        .await
        .unwrap();
    f.t.clock.advance(30 * DAY);
    assert!(
        purge_deleted_accounts(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .purged
            .is_empty()
    );
}

#[tokio::test]
async fn the_grace_period_is_an_instance_setting() {
    let f = Fixture::new().await;
    carol(&f).await;
    assert_eq!(users::account_deletion_grace_days(f.ctx()).await.unwrap(), 7);
    assert_eq!(
        users::set_account_deletion_grace_days(f.ctx(), &user(f.bob, false), 1).await,
        Err(Error::Forbidden)
    );
    assert_eq!(
        users::set_account_deletion_grace_days(f.ctx(), &Actor::System, 1000).await,
        Err(Error::invalid("days", codes::OUT_OF_RANGE))
    );
    users::set_account_deletion_grace_days(f.ctx(), &user(f.admin, true), 2)
        .await
        .unwrap();
    let scheduled = request_account_deletion(f.ctx(), &Actor::System, ask("carol"))
        .await
        .unwrap();
    assert_eq!(scheduled.due_at, T0.checked_add(2 * DAY).unwrap());
}

#[tokio::test]
async fn an_account_that_gained_a_repository_is_skipped_by_the_purge() {
    let f = Fixture::new().await;
    let id = carol(&f).await;
    request_account_deletion(f.ctx(), &Actor::System, ask("carol"))
        .await
        .unwrap();
    // An administrator moves a repository to the pending account during the grace period.
    let repo = f.create(f.alice, "gift", Visibility::Public).await;
    let mut tx = f.t.store.write().await.unwrap();
    cove_store::repos::set_owner(&mut tx, repo.id, id, T0)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    f.t.clock.advance(8 * DAY);
    let report = purge_deleted_accounts(f.ctx(), &Actor::System).await.unwrap();
    assert!(report.purged.is_empty());
    assert_eq!(report.blocked, [id]);
    assert!(
        users::get_user(f.ctx(), &Actor::System, UserRef::Id(id))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn what_the_user_wrote_stays_with_the_ghost_as_author() {
    let f = Fixture::new().await;
    let carol_id = carol(&f).await;
    let repo = f.create(f.bob, "project", Visibility::Public).await;
    let carol_actor = user(carol_id, false);
    let issue = issues::create_issue(
        f.ctx(),
        &carol_actor,
        CreateIssue {
            repo: repo.id.into(),
            title: "A bug".into(),
            body: "it breaks".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(issue.author.as_ref().map(|a| a.name.as_str()), Some("carol"));
    let bobs = user(f.bob, false);
    let by_bob = issues::create_issue(
        f.ctx(),
        &bobs,
        CreateIssue {
            repo: repo.id.into(),
            title: "Bob's".into(),
            body: "mine".into(),
        },
    )
    .await
    .unwrap();
    let comment = issues::create_comment(
        f.ctx(),
        &carol_actor,
        CreateComment {
            issue: IssueRef::new(repo.id, issue.number),
            body: "also here".into(),
        },
    )
    .await
    .unwrap();
    let on_bobs = issues::create_comment(
        f.ctx(),
        &carol_actor,
        CreateComment {
            issue: IssueRef::new(repo.id, by_bob.number),
            body: "me too".into(),
        },
    )
    .await
    .unwrap();

    request_account_deletion(f.ctx(), &Actor::System, ask("carol"))
        .await
        .unwrap();
    f.t.clock.advance(7 * DAY);
    assert_eq!(
        purge_deleted_accounts(f.ctx(), &Actor::System)
            .await
            .unwrap()
            .purged,
        [carol_id]
    );

    // The issue and the comments stay, with no author: the interfaces show the ghost.
    let kept = issues::get_issue(f.ctx(), &bobs, IssueRef::new(repo.id, issue.number))
        .await
        .unwrap();
    assert_eq!(kept.title, "A bug");
    assert_eq!(kept.body, "it breaks");
    assert!(kept.author.is_none());
    assert_eq!(kept.comment_count, 1);
    let page = issues::list_timeline(
        f.ctx(),
        &bobs,
        IssueRef::new(repo.id, issue.number),
        crate::PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(
        matches!(&page.items[0].event, issues::TimelineEvent::Comment { body, .. } if body == "also here")
    );
    assert!(page.items[0].actor.is_none());
    let _ = (comment, on_bobs);
    // Bob's own issue is untouched, and carol's comment on it stays as well.
    let theirs = issues::get_issue(f.ctx(), &bobs, IssueRef::new(repo.id, by_bob.number))
        .await
        .unwrap();
    assert_eq!(theirs.author.as_ref().map(|a| a.name.as_str()), Some("bob"));
    assert_eq!(theirs.comment_count, 1);
}

#[tokio::test]
async fn the_export_holds_the_data_of_the_user_and_no_secrets() {
    let f = Fixture::new().await;
    let carol_id = carol(&f).await;
    let repo = f.create(f.bob, "project", Visibility::Public).await;
    let carol_actor = user(carol_id, false);
    let created = tokens::create_token(
        f.ctx(),
        &carol_actor,
        CreateToken {
            name: "ci".into(),
            scopes: Scopes::parse("read:repository").unwrap(),
            ..CreateToken::default()
        },
    )
    .await
    .unwrap();
    let secret = created.secret.expose().to_owned();
    let signed = sign_in(&f, "carol", PASSWORD).await.unwrap();
    users::update_profile(
        f.ctx(),
        &carol_actor,
        users::UpdateProfile {
            user: UserRef::Id(carol_id),
            biography: Some("I write tests".into()),
            website: None,
        },
    )
    .await
    .unwrap();
    let mut numbers = Vec::new();
    for i in 0..3 {
        let issue = issues::create_issue(
            f.ctx(),
            &carol_actor,
            CreateIssue {
                repo: repo.id.into(),
                title: format!("issue {i}"),
                body: format!("body {i} with \"quotes\" and \u{e4}"),
            },
        )
        .await
        .unwrap();
        numbers.push(issue.number);
        issues::create_comment(
            f.ctx(),
            &carol_actor,
            CreateComment {
                issue: IssueRef::new(repo.id, issue.number),
                body: format!("comment {i}"),
            },
        )
        .await
        .unwrap();
    }

    // Others do not export it.
    assert_eq!(
        export_account(f.ctx(), &user(f.bob, false), UserRef::Id(carol_id))
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    let mut stream = export_account(f.ctx(), &carol_actor, UserRef::Id(carol_id))
        .await
        .unwrap();
    let mut chunks = 0;
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next_chunk().await.unwrap() {
        chunks += 1;
        bytes.extend_from_slice(&chunk);
    }
    assert!(
        chunks >= 3,
        "head, issues and comments are separate chunks: {chunks}"
    );
    let text = String::from_utf8(bytes).unwrap();
    let doc: serde_json::Value = serde_json::from_str(&text).expect("one JSON document");

    assert_eq!(doc["format"], "ferabido-cove-account-export");
    assert_eq!(doc["account"]["name"], "carol");
    assert_eq!(doc["account"]["email"], "carol@example.com");
    assert_eq!(doc["profile"]["biography"], "I write tests");
    assert_eq!(doc["tokens"][0]["name"], "ci");
    assert_eq!(doc["issues"].as_array().unwrap().len(), 3);
    assert_eq!(doc["issues"][1]["title"], "issue 1");
    assert_eq!(doc["issues"][1]["repository"], "bob/project");
    assert_eq!(doc["comments"].as_array().unwrap().len(), 3);
    assert_eq!(doc["truncated"]["issues"], false);

    // No secrets: not the password, the token value, the session value, nor any hash.
    for forbidden in [
        PASSWORD,
        secret.as_str(),
        signed.secret.expose(),
        "argon2",
        "$argon",
    ] {
        assert!(
            !text.contains(forbidden),
            "the export must not contain {forbidden}"
        );
    }
    for field in ["password", "token_hash", "session_hash", "client_secret"] {
        assert!(!text.contains(&format!("\"{field}\"")), "{field}");
    }
    // An administrator may export for the user.
    assert!(
        export_account(f.ctx(), &user(f.admin, true), UserRef::Id(carol_id))
            .await
            .is_ok()
    );
    let _ = make_user;
}

#[tokio::test]
async fn deletion_and_device_events_are_in_the_security_log() {
    use crate::security_log::{SecurityLogQuery, list_instance_security_log};
    let f = Fixture::new().await;
    carol(&f).await;
    let signed = sign_in(&f, "carol", PASSWORD).await.unwrap();
    request_account_deletion(f.ctx(), &signed.actor, ask("carol"))
        .await
        .unwrap();
    cancel_account_deletion(f.ctx(), &Actor::System, UserRef::Name("carol".into()))
        .await
        .unwrap();
    request_account_deletion(f.ctx(), &Actor::System, ask("carol"))
        .await
        .unwrap();
    f.t.clock.advance(8 * DAY);
    purge_deleted_accounts(f.ctx(), &Actor::System).await.unwrap();

    let page = list_instance_security_log(
        f.ctx(),
        &Actor::System,
        SecurityLogQuery::default(),
        crate::PageRequest::first().with_limit(100),
    )
    .await
    .unwrap();
    let kinds: Vec<&str> = page.items.iter().map(|e| e.kind.as_str()).collect();
    for kind in [
        "user.new_device_sign_in",
        "user.deletion_requested",
        "user.deletion_cancelled",
        "user.deleted",
    ] {
        assert!(kinds.contains(&kind), "{kind} missing in {kinds:?}");
    }
}
