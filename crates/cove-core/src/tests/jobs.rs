//! E01.11: queueing inside the unit of work, and the administrators' view of the queue.

use std::time::Duration;

use super::TestCtx;
use crate::jobs::{self, JobQuery, JobState, NewJob};
use crate::security_log::{self, SecurityLogQuery};
use crate::{Actor, Error, PageRequest, Scopes, TokenActor, TokenId, UserActor, UserId, codes};

fn admin_token(scopes: &str) -> Actor {
    Actor::Token(TokenActor::new(
        UserId::new(1),
        true,
        TokenId::new(9),
        Scopes::parse(scopes).unwrap(),
        None,
        false,
    ))
}

async fn list(t: &TestCtx, query: JobQuery) -> Vec<jobs::JobInfo> {
    jobs::list_jobs(
        &t.ctx,
        &Actor::System,
        query,
        PageRequest::first().with_limit(100),
    )
    .await
    .unwrap()
    .items
}

#[tokio::test]
async fn a_job_queued_in_a_rolled_back_unit_of_work_does_not_exist() {
    let t = TestCtx::new().await;
    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    uow.enqueue(&NewJob::new("mail.send")).await.unwrap();
    uow.rollback().await.unwrap();
    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    uow.enqueue(&NewJob::new("mail.send")).await.unwrap();
    drop(uow);
    assert!(list(&t, JobQuery::default()).await.is_empty());

    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    let queued = uow
        .enqueue(
            &NewJob::new("mail.send")
                .payload(&serde_json::json!({"to": "a@example.com"}))
                .unwrap(),
        )
        .await
        .unwrap();
    uow.commit().await.unwrap();
    let jobs = list(&t, JobQuery::default()).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].id, queued.id());
    assert_eq!(jobs[0].state, JobState::Pending);
    assert_eq!(jobs[0].payload, r#"{"to":"a@example.com"}"#);
}

#[tokio::test]
async fn the_standalone_form_is_for_the_system_only() {
    let t = TestCtx::new().await;
    let job = NewJob::new("x").unique("k").delay(Duration::from_secs(60));
    let admin = Actor::User(UserActor::new(UserId::new(1), true));
    assert_eq!(jobs::enqueue(&t.ctx, &admin, &job).await, Err(Error::Forbidden));
    let first = jobs::enqueue(&t.ctx, &Actor::System, &job).await.unwrap();
    let second = jobs::enqueue(&t.ctx, &Actor::System, &job).await.unwrap();
    assert_eq!(second, jobs::Enqueued::Duplicate(first.id()));
    let listed = list(&t, JobQuery::default()).await;
    assert!(listed[0].run_at > t.ctx.now(), "the delay applies");
}

#[tokio::test]
async fn only_administrators_see_and_change_the_queue() {
    let t = TestCtx::new().await;
    let id = jobs::enqueue(&t.ctx, &Actor::System, &NewJob::new("x"))
        .await
        .unwrap()
        .id();
    let user = Actor::User(UserActor::new(UserId::new(2), false));
    for (actor, error) in [
        (Actor::Anonymous, Error::Unauthenticated),
        (user, Error::Forbidden),
        (admin_token("write:repository"), Error::Forbidden),
    ] {
        let page = PageRequest::first();
        assert_eq!(
            jobs::list_jobs(&t.ctx, &actor, JobQuery::default(), page)
                .await
                .map(|_| ()),
            Err(error.clone()),
            "{actor:?}"
        );
        assert_eq!(
            jobs::job_counts(&t.ctx, &actor).await.map(|_| ()),
            Err(error.clone())
        );
        assert_eq!(
            jobs::retry_job(&t.ctx, &actor, id).await.map(|_| ()),
            Err(error.clone())
        );
        assert_eq!(jobs::delete_job(&t.ctx, &actor, id).await, Err(error));
    }
    // Reading needs read:admin, changing write:admin.
    let reader = admin_token("read:admin");
    jobs::list_jobs(&t.ctx, &reader, JobQuery::default(), PageRequest::first())
        .await
        .unwrap();
    assert_eq!(jobs::delete_job(&t.ctx, &reader, id).await, Err(Error::Forbidden));
    assert_eq!(list(&t, JobQuery::default()).await.len(), 1);
}

#[tokio::test]
async fn lists_filter_page_and_count() {
    let t = TestCtx::new().await;
    for n in 0..5 {
        let name = if n % 2 == 0 { "a" } else { "b" };
        jobs::enqueue(&t.ctx, &Actor::System, &NewJob::new(name))
            .await
            .unwrap();
    }
    let first = jobs::list_jobs(
        &t.ctx,
        &Actor::System,
        JobQuery::default(),
        PageRequest::first().with_limit(2),
    )
    .await
    .unwrap();
    assert_eq!(first.items.len(), 2);
    assert!(first.items[0].id > first.items[1].id, "newest first");
    let next = jobs::list_jobs(
        &t.ctx,
        &Actor::System,
        JobQuery::default(),
        PageRequest::after(first.next_cursor.unwrap()).with_limit(10),
    )
    .await
    .unwrap();
    assert_eq!(next.items.len(), 3);
    assert!(next.next_cursor.is_none());
    let only_a = list(
        &t,
        JobQuery {
            name: Some("a".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(only_a.len(), 3);
    assert!(
        list(
            &t,
            JobQuery {
                state: Some(JobState::Dead),
                ..Default::default()
            }
        )
        .await
        .is_empty()
    );
    let counts = jobs::job_counts(&t.ctx, &Actor::System).await.unwrap();
    assert_eq!(
        counts
            .iter()
            .map(|c| (c.name.as_str(), c.state, c.count))
            .collect::<Vec<_>>(),
        [("a", JobState::Pending, 3), ("b", JobState::Pending, 2)]
    );
}

/// Parks a job as dead the way a worker does.
async fn make_dead(t: &TestCtx, id: i64) {
    let now = t.ctx.now();
    let mut tx = t.ctx.store().write().await.unwrap();
    cove_store::jobs::claim(
        &mut tx,
        "w",
        now,
        now.checked_add(Duration::from_secs(60)).unwrap(),
    )
    .await
    .unwrap();
    assert!(
        cove_store::jobs::bury(&mut tx, id, "w", "smtp refused", now)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_dead_job_can_be_retried_or_deleted_and_both_are_logged() {
    let t = TestCtx::new().await;
    let a = jobs::enqueue(&t.ctx, &Actor::System, &NewJob::new("mail.send").max_attempts(1))
        .await
        .unwrap()
        .id();
    // A pending job cannot be retried (it is not dead).
    assert_eq!(
        jobs::retry_job(&t.ctx, &Actor::System, a).await.map(|_| ()),
        Err(Error::NotFound)
    );
    make_dead(&t, a).await;
    let dead = jobs::get_job(&t.ctx, &Actor::System, a).await.unwrap();
    assert_eq!(dead.state, JobState::Dead);
    assert_eq!(dead.last_error.as_deref(), Some("smtp refused"));
    let retried = jobs::retry_job(&t.ctx, &Actor::System, a).await.unwrap();
    assert_eq!(retried.state, JobState::Pending);
    assert_eq!(retried.attempts, 0);

    jobs::delete_job(&t.ctx, &Actor::System, a).await.unwrap();
    assert_eq!(
        jobs::get_job(&t.ctx, &Actor::System, a).await,
        Err(Error::NotFound)
    );
    assert_eq!(
        jobs::delete_job(&t.ctx, &Actor::System, a).await,
        Err(Error::NotFound)
    );

    let entries = security_log::list_instance_security_log(
        &t.ctx,
        &Actor::System,
        SecurityLogQuery::default(),
        PageRequest::first(),
    )
    .await
    .unwrap()
    .items;
    let kinds: Vec<_> = entries.iter().map(|e| e.kind.as_str()).collect();
    assert!(
        kinds.contains(&"instance.job_retried") && kinds.contains(&"instance.job_deleted"),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn a_running_job_cannot_be_deleted_and_a_retry_that_collides_is_a_conflict() {
    let t = TestCtx::new().await;
    let job = NewJob::new("x").unique("k").max_attempts(1);
    let a = jobs::enqueue(&t.ctx, &Actor::System, &job).await.unwrap().id();
    let now = t.ctx.now();
    let mut tx = t.ctx.store().write().await.unwrap();
    cove_store::jobs::claim(
        &mut tx,
        "w",
        now,
        now.checked_add(Duration::from_secs(60)).unwrap(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        jobs::delete_job(&t.ctx, &Actor::System, a).await,
        Err(Error::conflict(codes::CURRENT_VERSION))
    );
    let mut tx = t.ctx.store().write().await.unwrap();
    cove_store::jobs::bury(&mut tx, a, "w", "e", now).await.unwrap();
    tx.commit().await.unwrap();
    // A new job with the same key is queued; the dead one cannot come back beside it.
    jobs::enqueue(&t.ctx, &Actor::System, &job).await.unwrap();
    assert_eq!(
        jobs::retry_job(&t.ctx, &Actor::System, a).await.map(|_| ()),
        Err(Error::conflict(codes::ALREADY_EXISTS))
    );
}
