//! Actions runners (E22.1): registration tokens, registering and declaring, authenticating a runner and
//! the management of runners in the three scopes.

use std::time::Duration;

use super::repos::{Fixture, invalid, user};
use super::repos_access::collaborate;
use crate::actions::runners::{self, RegisterRunner, RunnerStatus};
use crate::actions::{RunnerScope, label_name};
use crate::orgs::{self, CreateOrganization};
use crate::repos::{Role, Visibility};
use crate::{Actor, Error, PageRequest};

fn input(token: &str, name: &str, labels: &[&str]) -> RegisterRunner {
    RegisterRunner {
        name: name.to_owned(),
        token: token.to_owned(),
        version: "v0.2.11".to_owned(),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        ..Default::default()
    }
}

#[test]
fn a_label_name_is_what_stands_before_the_first_colon() {
    assert_eq!(label_name("ubuntu-latest:docker://node:20"), "ubuntu-latest");
    assert_eq!(label_name("self-hosted"), "self-hosted");
    assert_eq!(label_name("host:host"), "host");
}

#[tokio::test]
async fn an_instance_runner_registers_declares_and_is_managed_by_administrators() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let admin = user(f.admin, true);

    // Only administrators make the instance token.
    assert_eq!(
        runners::reset_registration_token(ctx, &user(f.alice, false), RunnerScope::Instance)
            .await
            .unwrap_err(),
        Error::Forbidden
    );
    assert_eq!(
        runners::reset_registration_token(ctx, &Actor::Anonymous, RunnerScope::Instance)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        runners::registration_token_info(ctx, &admin, RunnerScope::Instance)
            .await
            .unwrap(),
        None
    );
    let token = runners::reset_registration_token(ctx, &admin, RunnerScope::Instance)
        .await
        .unwrap();
    assert_eq!(token.value.len(), 40);
    assert!(
        !format!("{token:?}").contains(&token.value),
        "the value stays out of Debug"
    );
    assert!(
        runners::registration_token_info(ctx, &admin, RunnerScope::Instance)
            .await
            .unwrap()
            .is_some()
    );

    let made = runners::register_runner(
        ctx,
        input(
            &token.value,
            "box",
            &["ubuntu-latest:docker://node:20", "self-hosted"],
        ),
    )
    .await
    .unwrap();
    assert_eq!(made.runner.name, "box");
    assert_eq!(made.runner.scope, RunnerScope::Instance);
    assert_eq!(made.runner.labels.len(), 2);
    assert_eq!(made.runner.status, RunnerStatus::Idle);
    assert_eq!(made.token.len(), 40);
    assert!(!format!("{made:?}").contains(&made.token));

    // The runner proves itself with uuid and secret; nothing else works.
    let auth = runners::authenticate_runner(ctx, &made.runner.uuid, &made.token)
        .await
        .unwrap();
    assert_eq!(auth.id(), made.runner.id);
    for (uuid, token) in [
        (made.runner.uuid.as_str(), "wrong"),
        (made.runner.uuid.as_str(), ""),
        ("unknown", made.token.as_str()),
        ("", ""),
    ] {
        assert_eq!(
            runners::authenticate_runner(ctx, uuid, token).await.unwrap_err(),
            Error::Unauthenticated
        );
    }

    // Declare replaces version and labels.
    let declared = runners::declare_runner(
        ctx,
        &auth,
        "v0.3.0",
        &["linux".to_owned(), "linux".to_owned()],
        &[],
    )
    .await
    .unwrap();
    assert_eq!(declared.version, "v0.3.0");
    assert_eq!(
        declared.labels,
        vec!["linux".to_owned()],
        "duplicates are dropped"
    );

    // Management.
    let page = runners::list_runners(ctx, &admin, RunnerScope::Instance, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(
        runners::list_runners(
            ctx,
            &user(f.alice, false),
            RunnerScope::Instance,
            PageRequest::first()
        )
        .await
        .unwrap_err(),
        Error::Forbidden
    );
    let off = runners::set_runner_disabled(ctx, &admin, RunnerScope::Instance, made.runner.id, true)
        .await
        .unwrap();
    assert!(off.disabled);
    // A runner of another scope is not found through this one.
    assert_eq!(
        runners::get_runner(ctx, &admin, RunnerScope::Owner { owner: f.alice }, made.runner.id)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    runners::delete_runner(ctx, &admin, RunnerScope::Instance, made.runner.id)
        .await
        .unwrap();
    assert_eq!(
        runners::authenticate_runner(ctx, &made.runner.uuid, &made.token)
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
}

#[tokio::test]
async fn a_new_registration_token_replaces_the_old_one_and_bad_input_is_refused() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let admin = user(f.admin, true);
    let first = runners::reset_registration_token(ctx, &admin, RunnerScope::Instance)
        .await
        .unwrap();
    let second = runners::reset_registration_token(ctx, &admin, RunnerScope::Instance)
        .await
        .unwrap();
    assert_ne!(first.value, second.value);
    assert_eq!(
        runners::register_runner(ctx, input(&first.value, "a", &[]))
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        runners::register_runner(ctx, input("", "a", &[]))
            .await
            .unwrap_err(),
        Error::Unauthenticated
    );
    assert_eq!(
        runners::register_runner(ctx, input(&second.value, "", &[]))
            .await
            .unwrap_err(),
        invalid(&[("name", "required")])
    );
    assert_eq!(
        runners::register_runner(ctx, input(&second.value, &"x".repeat(256), &[]))
            .await
            .unwrap_err(),
        invalid(&[("name", "too_long")])
    );
    assert_eq!(
        runners::register_runner(ctx, input(&second.value, "a", &["ok", " "]))
            .await
            .unwrap_err(),
        invalid(&[("labels", "invalid")])
    );
    // One token registers many runners.
    for name in ["one", "two"] {
        runners::register_runner(ctx, input(&second.value, name, &[]))
            .await
            .unwrap();
    }
    let page = runners::list_runners(
        ctx,
        &admin,
        RunnerScope::Instance,
        PageRequest::first().with_limit(1),
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.next_cursor.is_some());
}

#[tokio::test]
async fn a_runner_is_offline_when_it_has_not_called_for_a_minute() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let admin = user(f.admin, true);
    let token = runners::reset_registration_token(ctx, &admin, RunnerScope::Instance)
        .await
        .unwrap();
    let made = runners::register_runner(ctx, input(&token.value, "box", &[]))
        .await
        .unwrap();
    f.t.clock.advance(Duration::from_secs(61));
    let seen = runners::get_runner(ctx, &admin, RunnerScope::Instance, made.runner.id)
        .await
        .unwrap();
    assert_eq!(seen.status, RunnerStatus::Offline);
    runners::authenticate_runner(ctx, &made.runner.uuid, &made.token)
        .await
        .unwrap();
    let seen = runners::get_runner(ctx, &admin, RunnerScope::Instance, made.runner.id)
        .await
        .unwrap();
    assert_eq!(seen.status, RunnerStatus::Idle, "a call brings it back");
}

#[tokio::test]
async fn owner_and_repository_runners_follow_the_rights_of_the_owner_and_the_repository() {
    let f = Fixture::new().await;
    let ctx = f.ctx();
    let (alice, bob) = (user(f.alice, false), user(f.bob, false));

    // A user's own runners.
    let own = RunnerScope::Owner { owner: f.alice };
    assert_eq!(
        runners::reset_registration_token(ctx, &bob, own)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    let token = runners::reset_registration_token(ctx, &alice, own).await.unwrap();
    let made = runners::register_runner(ctx, input(&token.value, "mine", &["linux"]))
        .await
        .unwrap();
    assert_eq!(made.runner.scope, own);
    runners::get_runner(ctx, &alice, own, made.runner.id)
        .await
        .unwrap();
    assert!(
        runners::get_runner(ctx, &bob, own, made.runner.id).await.is_err(),
        "another user does not manage them"
    );
    runners::get_runner(ctx, &user(f.admin, true), own, made.runner.id)
        .await
        .unwrap();

    // An organization: owners manage, members do not, outsiders do not know it.
    let org = orgs::create_organization(
        ctx,
        &alice,
        CreateOrganization {
            name: "acme".to_owned(),
            visibility: crate::orgs::OrgVisibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let scope = RunnerScope::Owner { owner: org.id };
    assert_eq!(
        runners::reset_registration_token(ctx, &bob, scope)
            .await
            .unwrap_err(),
        Error::NotFound
    );
    runners::reset_registration_token(ctx, &alice, scope)
        .await
        .unwrap();

    // A repository: who may change its settings.
    let repo = f.create(f.alice, "demo", Visibility::Public).await;
    let scope = RunnerScope::Repository { repository: repo.id };
    assert!(runners::reset_registration_token(ctx, &bob, scope).await.is_err());
    collaborate(&f, repo.id, f.bob, Role::Write).await;
    assert_eq!(
        runners::reset_registration_token(ctx, &bob, scope)
            .await
            .unwrap_err(),
        Error::Forbidden,
        "write access is not the settings"
    );
    let token = runners::reset_registration_token(ctx, &alice, scope)
        .await
        .unwrap();
    let made = runners::register_runner(ctx, input(&token.value, "repo", &[]))
        .await
        .unwrap();
    assert_eq!(made.runner.scope, scope);
    let seen = runners::list_runners(ctx, &alice, scope, PageRequest::first())
        .await
        .unwrap();
    assert_eq!(seen.items.len(), 1);
}
