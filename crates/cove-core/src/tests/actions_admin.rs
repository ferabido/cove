//! Actions administration (E22.11): the switch of a repository, single workflows, the usage and the
//! retention of runs.

use std::time::Duration;

use super::actions_runs::setup;
use super::repos::user;
use crate::actions::admin;
use crate::actions::cleanup;
use crate::actions::events::{self, DispatchWorkflow};
use crate::actions::settings;
use crate::repos::RepoRef;
use crate::{Actor, Error};

const BOTH: &str =
    "on:\n  push:\n  workflow_dispatch:\njobs:\n  a:\n    runs-on: linux\n    steps: [{run: x}]\n";

#[tokio::test]
async fn actions_off_start_no_run_and_the_switch_is_for_admins() {
    let s = setup(BOTH).await;
    let ctx = s.f.ctx();
    let alice = user(s.f.alice, false);
    let repo = RepoRef::Id(s.repo);
    s.push(None, &s.head).await;
    assert_eq!(s.runs().await.len(), 1);

    assert!(matches!(
        admin::set_repository_enabled(ctx, &user(s.f.bob, false), repo.clone(), false).await,
        Err(Error::Forbidden)
    ));
    admin::set_repository_enabled(ctx, &alice, repo.clone(), false)
        .await
        .unwrap();
    let head2 = s.commit("a.txt", "second", 10);
    s.push(Some(&s.head), &head2).await;
    assert_eq!(s.runs().await.len(), 1, "no run while Actions are off");
    let off = events::dispatch_workflow(
        ctx,
        &alice,
        repo.clone(),
        DispatchWorkflow {
            workflow: "ci.yml".into(),
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(off, Err(Error::Conflict { code: "disabled" })));
    assert!(matches!(
        crate::actions::runs::rerun(ctx, &alice, repo.clone(), 1).await,
        Err(Error::Conflict { .. })
    ));

    admin::set_repository_enabled(ctx, &alice, repo.clone(), true)
        .await
        .unwrap();
    let head3 = s.commit("a.txt", "third", 20);
    s.push(Some(&head2), &head3).await;
    assert_eq!(s.runs().await.len(), 2);
}

#[tokio::test]
async fn a_workflow_can_be_switched_off_on_its_own() {
    let s = setup(BOTH).await;
    let ctx = s.f.ctx();
    let alice = user(s.f.alice, false);
    let repo = RepoRef::Id(s.repo);
    let list = admin::list_workflows(ctx, &Actor::Anonymous, repo.clone())
        .await
        .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].events, ["push", "workflow_dispatch"]);
    assert!(list[0].dispatchable && !list[0].disabled);

    admin::set_workflow_disabled(ctx, &alice, repo.clone(), &list[0].file, true)
        .await
        .unwrap();
    assert!(admin::list_workflows(ctx, &alice, repo.clone()).await.unwrap()[0].disabled);
    s.push(None, &s.head).await;
    assert!(s.runs().await.is_empty());
    assert_eq!(
        events::dispatch_workflow(
            ctx,
            &alice,
            repo.clone(),
            DispatchWorkflow {
                workflow: "ci.yml".into(),
                ..Default::default()
            }
        )
        .await
        .unwrap_err(),
        super::repos::invalid(&[("workflow", "disabled")])
    );
    admin::set_workflow_disabled(ctx, &alice, repo.clone(), &list[0].file, false)
        .await
        .unwrap();
    s.push(None, &s.head).await;
    assert_eq!(s.runs().await.len(), 1);
}

#[tokio::test]
async fn usage_is_counted_and_old_runs_are_removed() {
    let s = setup(BOTH).await;
    let ctx = s.f.ctx();
    let alice = user(s.f.alice, false);
    s.push(None, &s.head).await;
    let usage = admin::repository_usage(ctx, &alice, RepoRef::Id(s.repo))
        .await
        .unwrap();
    assert_eq!((usage.runs, usage.runs_open), (1, 1));
    assert!(matches!(
        admin::instance_usage(ctx, &alice).await,
        Err(Error::Forbidden)
    ));
    assert_eq!(
        admin::instance_usage(ctx, &user(s.f.admin, true))
            .await
            .unwrap()
            .total
            .runs,
        1
    );

    // An open run is never removed; a finished one when it is older than the retention.
    s.f.t.clock.advance(Duration::from_secs(400 * 86_400));
    assert_eq!(cleanup::cleanup_runs(ctx).await.unwrap(), 0);
    crate::actions::runs::cancel_run(ctx, &alice, RepoRef::Id(s.repo), 1)
        .await
        .unwrap();
    assert_eq!(cleanup::cleanup_runs(ctx).await.unwrap(), 0, "it ended just now");
    s.f.t.clock.advance(Duration::from_secs(400 * 86_400));
    assert_eq!(cleanup::cleanup_runs(ctx).await.unwrap(), 1);
    assert!(s.runs().await.is_empty());

    let admin_user = user(s.f.admin, true);
    let mut changed = settings::get_settings(ctx, &admin_user).await.unwrap();
    changed.run_retention_days = 30;
    settings::set_settings(ctx, &admin_user, changed).await.unwrap();
    assert_eq!(
        settings::get_settings(ctx, &admin_user)
            .await
            .unwrap()
            .run_retention_days,
        30
    );
}
