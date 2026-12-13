//! E20.2: the security log. Every action the issue lists writes an entry; the views, their permissions,
//! the filters, the retention and the guarantee that no secret reaches the log.

use std::net::IpAddr;
use std::time::Duration;

use super::repos::{Fixture, user};
use crate::collaborators::{self, AddCollaborator};
use crate::instance::{self, UpdateInstanceSettings};
use crate::oauth::applications::{self, CreateApplication, UpdateApplication};
use crate::orgs::{self, CreateOrganization, OrgRef, UpdateOrganization};
use crate::repos::{self, RepoRef, Role, StartTransfer};
use crate::security_log::{
    self, Outcome, SecurityEntry, SecurityLogQuery, list_instance_security_log,
    list_organization_security_log, list_own_security_log, purge_security_log,
};
use crate::sessions::{self, SignIn};
use crate::teams::{self, CreateTeam, TeamMemberInput, TeamRef};
use crate::tokens::{self, CreateToken};
use crate::users::{self, CreateUser, Credentials, SetPassword, UpdateUser, UserRef};
use crate::{Actor, ActorRef, Error, PageRequest, Scopes, UserId};

const PASSWORD: &str = "Tr0ub4dor&3";

async fn all(f: &Fixture) -> Vec<SecurityEntry> {
    let mut out = Vec::new();
    let mut page = PageRequest::first().with_limit(100);
    loop {
        let result = list_instance_security_log(f.ctx(), &Actor::System, SecurityLogQuery::default(), page)
            .await
            .unwrap();
        out.extend(result.items);
        match result.next_cursor {
            Some(cursor) => page = PageRequest::after(cursor),
            None => return out,
        }
    }
}

/// The newest entry of `kind`, if there is one.
async fn latest(f: &Fixture, kind: &str) -> Option<SecurityEntry> {
    all(f).await.into_iter().find(|e| e.kind == kind)
}

async fn expect(f: &Fixture, kind: &str) -> SecurityEntry {
    match latest(f, kind).await {
        Some(entry) => entry,
        None => {
            let kinds: Vec<String> = all(f).await.into_iter().map(|e| e.kind).collect();
            panic!("no entry of kind {kind}; the log has {kinds:?}");
        }
    }
}

fn sign_in_input(login: &str, password: &str) -> SignIn {
    SignIn::new(
        Credentials {
            login: login.to_owned(),
            password: password.into(),
        },
        Some("192.0.2.1".parse::<IpAddr>().unwrap()),
    )
}

async fn with_password(f: &Fixture, name: &str) -> UserId {
    let input = CreateUser {
        name: name.to_owned(),
        email: format!("{name}@example.com"),
        password: Some(PASSWORD.into()),
        ..Default::default()
    };
    users::create_user(f.ctx(), &Actor::System, input)
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn sign_ins_sign_outs_and_sessions_are_logged_without_the_login_that_was_tried() {
    let f = Fixture::new().await;
    let carol = with_password(&f, "carol").await;
    let ctx = f.ctx();

    sessions::sign_in(ctx, &Actor::Anonymous, sign_in_input("carol", "wrong"))
        .await
        .unwrap_err();
    let failed = expect(&f, "auth.sign_in").await;
    assert_eq!((failed.outcome, failed.subject), (Outcome::Failed, Some(carol)));
    assert_eq!(failed.actor, ActorRef::Anonymous);
    // An unknown login is logged without any name.
    sessions::sign_in(ctx, &Actor::Anonymous, sign_in_input("nobody-here", "x"))
        .await
        .unwrap_err();
    let unknown = expect(&f, "auth.sign_in").await;
    assert_eq!((unknown.outcome, unknown.subject), (Outcome::Failed, None));
    assert!(!format!("{unknown:?}").contains("nobody-here"));

    let signed = sessions::sign_in(ctx, &Actor::Anonymous, sign_in_input("carol", PASSWORD))
        .await
        .unwrap();
    let ok = expect(&f, "auth.sign_in").await;
    assert_eq!(
        (ok.outcome, ok.subject, ok.actor),
        (Outcome::Ok, Some(carol), ActorRef::User { user: carol })
    );

    // Throttled: blocked.
    for _ in 0..30 {
        let _ = sessions::sign_in(ctx, &Actor::Anonymous, sign_in_input("carol", "wrong")).await;
    }
    assert!(all(&f).await.iter().any(|e| e.outcome == Outcome::Blocked));

    sessions::revoke_session(ctx, &user(carol, false), signed.session.id)
        .await
        .unwrap();
    assert_eq!(expect(&f, "auth.session_revoked").await.subject, Some(carol));
    // The account is blocked by now; sign in through a fresh account to test the rest.
    let dave = with_password(&f, "dave").await;
    let s = sessions::sign_in(ctx, &Actor::Anonymous, sign_in_input("dave", PASSWORD))
        .await
        .unwrap();
    sessions::sign_out(ctx, s.secret.expose()).await.unwrap();
    assert_eq!(expect(&f, "auth.sign_out").await.subject, Some(dave));
    sessions::revoke_sessions(ctx, &user(dave, false), UserRef::Id(dave))
        .await
        .unwrap();
    assert_eq!(expect(&f, "auth.sessions_revoked").await.details["ended"], 0);
}

#[tokio::test]
async fn account_changes_tokens_and_applications_are_logged_without_secrets() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let carol = with_password(&f, "carol").await;
    let admin = user(f.admin, true);

    users::set_password(
        ctx,
        &user(carol, false),
        SetPassword {
            user: UserRef::Id(carol),
            current: Some(PASSWORD.into()),
            new: "Another-Passw0rd!".into(),
        },
    )
    .await
    .unwrap();
    let changed = expect(&f, "user.password_changed").await;
    assert_eq!(changed.subject, Some(carol));
    assert_eq!(changed.details["by_admin"], false);
    users::set_password(
        ctx,
        &admin,
        SetPassword {
            user: UserRef::Id(carol),
            current: None,
            new: "Third-Passw0rd!x".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        expect(&f, "user.password_changed").await.details["by_admin"],
        true
    );

    users::update_user(
        ctx,
        &admin,
        UpdateUser {
            user: UserRef::Id(carol),
            email: Some("carol@new.example".into()),
            ..UpdateUser::of(UserRef::Id(carol))
        },
    )
    .await
    .unwrap();
    assert_eq!(expect(&f, "user.updated").await.details["email_changed"], true);
    users::disable_user(ctx, &admin, UserRef::Id(carol))
        .await
        .unwrap();
    assert_eq!(expect(&f, "user.disabled").await.subject, Some(carol));
    users::enable_user(ctx, &admin, UserRef::Id(carol)).await.unwrap();
    assert_eq!(
        expect(&f, "user.enabled").await.actor,
        ActorRef::User { user: f.admin }
    );
    users::set_password_params(ctx, &Actor::System, crate::tests::TEST_PARAMS)
        .await
        .unwrap();
    expect(&f, "instance.password_params_changed").await;

    let created = tokens::create_token(
        ctx,
        &user(carol, false),
        CreateToken {
            name: "ci".into(),
            scopes: Scopes::parse("read:repository").unwrap(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let entry = expect(&f, "token.created").await;
    assert_eq!(entry.subject, Some(carol));
    assert_eq!(entry.details["name"], "ci");
    tokens::revoke_token(ctx, &user(carol, false), created.token.id)
        .await
        .unwrap();
    assert_eq!(expect(&f, "token.revoked").await.subject, Some(carol));

    let app = applications::create_application(
        ctx,
        &user(carol, false),
        CreateApplication {
            owner: None,
            name: "tool".into(),
            redirect_uris: vec!["https://tool.example/cb".into()],
            confidential: true,
        },
    )
    .await
    .unwrap();
    expect(&f, "oauth.application_created").await;
    let id = app.application.id;
    applications::update_application(
        ctx,
        &user(carol, false),
        UpdateApplication {
            application: id,
            name: Some("tool2".into()),
            redirect_uris: None,
        },
    )
    .await
    .unwrap();
    expect(&f, "oauth.application_updated").await;
    applications::rotate_application_secret(ctx, &user(carol, false), id)
        .await
        .unwrap();
    expect(&f, "oauth.application_secret_rotated").await;
    applications::delete_application(ctx, &user(carol, false), id)
        .await
        .unwrap();
    expect(&f, "oauth.application_deleted").await;
    crate::oauth::oidc::rotate_signing_key(ctx, &admin).await.unwrap();
    expect(&f, "oauth.signing_key_rotated").await;

    instance::update_instance_settings(
        ctx,
        &admin,
        UpdateInstanceSettings {
            audit_retention_days: Some(30),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        expect(&f, "instance.settings_updated").await.details["changed"],
        serde_json::json!(["audit_retention_days"])
    );

    // Nothing secret anywhere in the log.
    let dump = format!("{:?}", all(&f).await);
    for secret in [
        PASSWORD,
        "Another-Passw0rd!",
        "Third-Passw0rd!x",
        created.secret.expose(),
    ] {
        assert!(!dump.contains(secret), "a secret reached the log");
    }
}

#[tokio::test]
async fn events_of_the_services_are_logged_with_subject_organization_and_repository() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let alice = user(f.alice, false);

    expect(&f, "user.created").await;
    let org = orgs::create_organization(
        ctx,
        &alice,
        CreateOrganization {
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        expect(&f, "organization.created").await.organization,
        Some(org.id)
    );
    orgs::update_organization(
        ctx,
        &alice,
        UpdateOrganization {
            description: Some("x".into()),
            ..UpdateOrganization::of(OrgRef::Id(org.id))
        },
    )
    .await
    .unwrap();
    expect(&f, "organization.updated").await;
    let team = teams::create_team(
        ctx,
        &alice,
        CreateTeam {
            org: OrgRef::Id(org.id),
            name: "devs".into(),
            description: None,
            role: Role::Write,
            units: None,
            includes_all_repositories: false,
            can_create_repositories: false,
        },
    )
    .await
    .unwrap();
    expect(&f, "team.created").await;
    teams::add_team_member(
        ctx,
        &alice,
        TeamMemberInput {
            team: TeamRef::Id(team.id),
            user: UserRef::Id(f.bob),
        },
    )
    .await
    .unwrap();
    let added = expect(&f, "team.member_added").await;
    assert_eq!((added.subject, added.organization), (Some(f.bob), Some(org.id)));

    let repo = f.create(f.alice, "tool", repos::Visibility::Private).await;
    collaborators::add_collaborator(
        ctx,
        &alice,
        AddCollaborator {
            repo: RepoRef::Id(repo.id),
            user: UserRef::Id(f.bob),
            role: Role::Read,
        },
    )
    .await
    .unwrap();
    let c = expect(&f, "repository.collaborator_added").await;
    assert_eq!((c.subject, c.repository), (Some(f.bob), Some(repo.id)));
    repos::start_transfer(
        ctx,
        &alice,
        StartTransfer {
            repo: RepoRef::Id(repo.id),
            new_owner: UserRef::Name("bob".into()),
        },
    )
    .await
    .unwrap();
    expect(&f, "repository.transfer_started").await;
    repos::delete_repository(ctx, &alice, RepoRef::Id(repo.id))
        .await
        .unwrap();
    expect(&f, "repository.deleted").await;
    teams::delete_team(ctx, &alice, TeamRef::Id(team.id))
        .await
        .unwrap();
    expect(&f, "team.deleted").await;
    orgs::delete_organization(ctx, &alice, OrgRef::Id(org.id))
        .await
        .unwrap();
    expect(&f, "organization.deleted").await;
}

#[tokio::test]
async fn the_views_show_each_audience_its_own_part() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));
    let org = orgs::create_organization(
        ctx,
        &alice,
        CreateOrganization {
            name: "acme".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    users::set_password(
        ctx,
        &Actor::System,
        SetPassword {
            user: UserRef::Id(f.bob),
            current: None,
            new: PASSWORD.into(),
        },
    )
    .await
    .unwrap();

    let own = |actor: Actor| async move {
        list_own_security_log(ctx, &actor, SecurityLogQuery::default(), PageRequest::first()).await
    };
    // Bob sees what was done to him (his password), Alice her organization; not each other's.
    let bobs = own(bob.clone()).await.unwrap();
    assert!(
        bobs.items
            .iter()
            .all(|e| e.subject == Some(f.bob) || e.actor == ActorRef::User { user: f.bob })
    );
    assert!(bobs.items.iter().any(|e| e.kind == "user.password_changed"));
    let alices = own(alice.clone()).await.unwrap();
    assert!(alices.items.iter().any(|e| e.kind == "organization.created"));
    assert!(alices.items.iter().all(|e| e.kind != "user.password_changed"));
    assert_eq!(own(Actor::Anonymous).await, Err(Error::Unauthenticated));
    assert_eq!(own(Actor::System).await, Err(Error::Forbidden));

    // The organization's owners read its log; others do not.
    let org_log = |actor: Actor| async move {
        list_organization_security_log(
            ctx,
            &actor,
            OrgRef::Id(org.id),
            SecurityLogQuery::default(),
            PageRequest::first(),
        )
        .await
    };
    let page = org_log(alice.clone()).await.unwrap();
    assert!(page.items.iter().all(|e| e.organization == Some(org.id)));
    assert!(page.items.iter().any(|e| e.kind == "organization.created"));
    assert!(matches!(
        org_log(bob.clone()).await,
        Err(Error::Forbidden | Error::NotFound)
    ));
    assert!(
        org_log(user(f.admin, true)).await.is_ok(),
        "administrators may read it"
    );

    // The instance view is for administrators.
    let instance = |actor: Actor| async move {
        list_instance_security_log(ctx, &actor, SecurityLogQuery::default(), PageRequest::first()).await
    };
    assert_eq!(instance(alice.clone()).await.map(|_| ()), Err(Error::Forbidden));
    assert_eq!(
        instance(Actor::Anonymous).await.map(|_| ()),
        Err(Error::Unauthenticated)
    );
    assert!(instance(user(f.admin, true)).await.unwrap().items.len() >= 4);
}

#[tokio::test]
async fn lists_page_newest_first_and_filter() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let carol = with_password(&f, "carol").await;
    for _ in 0..3 {
        sessions::sign_in(ctx, &Actor::Anonymous, sign_in_input("carol", "wrong"))
            .await
            .unwrap_err();
        f.t.clock.advance(Duration::from_secs(60));
    }
    let everything = all(&f).await;
    assert!(everything.windows(2).all(|w| w[0].id > w[1].id), "newest first");

    let first = list_instance_security_log(
        ctx,
        &Actor::System,
        SecurityLogQuery::default(),
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 2);
    let rest = list_instance_security_log(
        ctx,
        &Actor::System,
        SecurityLogQuery::default(),
        PageRequest::after(first.next_cursor.unwrap()).with_limit(100),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len() + rest.items.len(), everything.len());

    let failed = list_instance_security_log(
        ctx,
        &Actor::System,
        SecurityLogQuery {
            kind: Some("auth.sign_in".into()),
            outcome: Some(Outcome::Failed),
            ..Default::default()
        },
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(failed.items.len(), 3);
    assert!(failed.items.iter().all(|e| e.subject == Some(carol)));

    let bad = list_instance_security_log(
        ctx,
        &Actor::System,
        SecurityLogQuery {
            since: Some(ctx.now()),
            until: Some(ctx.now()),
            ..Default::default()
        },
        PageRequest::first(),
    )
    .await;
    assert!(matches!(bad, Err(Error::Invalid { .. })));
}

#[tokio::test]
async fn the_purge_removes_old_entries_by_the_retention_setting() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let admin = user(f.admin, true);
    with_password(&f, "carol").await;
    assert_eq!(purge_security_log(ctx, &admin).await, Err(Error::Forbidden));
    // 90 days by default: nothing is old yet.
    assert_eq!(purge_security_log(ctx, &Actor::System).await, Ok(0));
    let before = all(&f).await.len();
    f.t.clock.advance(Duration::from_secs(91 * 24 * 60 * 60));
    sessions::sign_in(ctx, &Actor::Anonymous, sign_in_input("carol", "wrong"))
        .await
        .unwrap_err();
    let purged = purge_security_log(ctx, &Actor::System).await.unwrap();
    assert_eq!(purged as usize, before);
    assert_eq!(all(&f).await.len(), 1);
    // 0 keeps everything.
    instance::update_instance_settings(
        ctx,
        &admin,
        UpdateInstanceSettings {
            audit_retention_days: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    f.t.clock.advance(Duration::from_secs(1000 * 24 * 60 * 60));
    assert_eq!(purge_security_log(ctx, &Actor::System).await, Ok(0));
    assert!(security_log::is_security_event("auth.sign_in"));
}

#[tokio::test]
async fn the_setup_the_registration_policy_and_approvals_are_logged() {
    use super::TestCtx;
    use crate::setup::{self, SetupInput, SetupToken};
    use crate::users::{Password, Register, RegistrationPolicy, UpdateRegistrationSettings};

    let t = TestCtx::new().await;
    let token = SetupToken::generate().unwrap();
    let created = setup::complete_setup(
        &t.ctx,
        &token,
        SetupInput {
            token: token.expose().to_owned(),
            admin: CreateUser {
                name: "root".into(),
                email: "root@example.com".into(),
                password: Some(Password::new("a long setup passphrase")),
                ..Default::default()
            },
            instance_name: Some("Example".into()),
            base_url: None,
        },
    )
    .await
    .unwrap();
    let admin = user(created.user.id, true);
    users::update_registration_settings(
        &t.ctx,
        &admin,
        UpdateRegistrationSettings {
            policy: Some(RegistrationPolicy::Approval),
            email_domains: None,
        },
    )
    .await
    .unwrap();
    let done = users::register(
        &t.ctx,
        &Actor::Anonymous,
        Register {
            name: "bob".into(),
            email: "bob@example.com".into(),
            display_name: None,
            password: Password::new("a long enough passphrase"),
        },
    )
    .await
    .unwrap();
    users::approve_user(&t.ctx, &admin, UserRef::Id(done.user.id))
        .await
        .unwrap();
    let page = list_instance_security_log(
        &t.ctx,
        &Actor::System,
        SecurityLogQuery::default(),
        PageRequest::first(),
    )
    .await
    .unwrap();
    for kind in [
        "instance.setup_completed",
        "instance.registration_updated",
        "user.approved",
        "user.created",
    ] {
        assert!(page.items.iter().any(|e| e.kind == kind), "{kind}");
    }
}
