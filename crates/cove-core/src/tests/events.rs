//! The event bus and the unit of work (E01.10): delivery after commit only, isolation of failing
//! subscribers.

use std::sync::{Arc, Mutex};

use cove_store::ids::UserId;
use cove_store::meta;
use tokio::sync::Notify;

use super::{T0, TestCtx};
use crate::events::{Envelope, Event, EventBus, UserCreated};
use crate::{Actor, ActorRef, UserActor};

/// What a subscriber saw: `(subscriber, user id of the event)`.
type Seen = Arc<Mutex<Vec<(&'static str, i64)>>>;

fn user_created(id: i64) -> Event {
    Event::UserCreated(UserCreated::new(UserId::new(id), format!("user{id}")))
}

fn user_of(envelope: &Envelope) -> i64 {
    match &envelope.event {
        Event::UserCreated(created) => created.user.get(),
        other => panic!("unexpected event {other:?}"),
    }
}

fn record(seen: &Seen, name: &'static str, envelope: &Envelope) {
    seen.lock().unwrap().push((name, user_of(envelope)));
}

/// A bus with one inline and one task subscriber that record what they see.
fn recording_bus(seen: &Seen) -> EventBus {
    let inline = seen.clone();
    let task = seen.clone();
    EventBus::builder()
        .inline("inline", move |envelope| {
            record(&inline, "inline", envelope);
            Ok(())
        })
        .task("task", move |envelope| {
            let task = task.clone();
            async move {
                record(&task, "task", &envelope);
                Ok(())
            }
        })
        .build()
}

fn seen(seen: &Seen) -> Vec<(&'static str, i64)> {
    let mut all = seen.lock().unwrap().clone();
    all.sort();
    all
}

#[tokio::test]
async fn events_are_delivered_after_the_commit() {
    let log: Seen = Seen::default();
    let t = TestCtx::with_events(recording_bus(&log)).await;
    let actor = Actor::User(UserActor::new(UserId::new(7), false));

    let mut uow = t.ctx.write(&actor).await.unwrap();
    let now = uow.now();
    meta::set(uow.tx(), "k", "v", now).await.unwrap();
    uow.publish(user_created(1));
    uow.publish(user_created(2));
    tokio::task::yield_now().await;
    assert!(seen(&log).is_empty(), "delivered before the commit");

    uow.commit().await.unwrap();
    // Inline subscribers have run when the commit returns.
    assert_eq!(seen(&log), [("inline", 1), ("inline", 2)]);
    t.ctx.events().wait_idle().await;
    assert_eq!(
        seen(&log),
        [("inline", 1), ("inline", 2), ("task", 1), ("task", 2)]
    );
    assert_eq!(
        meta::get(t.store.reader(), "k").await.unwrap().as_deref(),
        Some("v")
    );
}

#[tokio::test]
async fn envelopes_carry_actor_and_command_time() {
    let envelopes: Arc<Mutex<Vec<Envelope>>> = Arc::default();
    let sink = envelopes.clone();
    let bus = EventBus::builder()
        .inline("collect", move |envelope| {
            sink.lock().unwrap().push(envelope.clone());
            Ok(())
        })
        .build();
    let t = TestCtx::with_events(bus).await;

    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    // The command's time is taken when it starts; later clock changes do not move it.
    t.clock.advance(std::time::Duration::from_secs(60));
    uow.publish(user_created(3));
    uow.commit().await.unwrap();

    let envelopes = envelopes.lock().unwrap();
    assert_eq!(*envelopes, [Envelope::new(user_created(3), ActorRef::System, T0)]);
    assert_eq!(envelopes[0].event.kind(), "user.created");
}

#[tokio::test]
async fn a_rolled_back_unit_of_work_delivers_nothing() {
    let log: Seen = Seen::default();
    let t = TestCtx::with_events(recording_bus(&log)).await;

    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    let now = uow.now();
    meta::set(uow.tx(), "k", "v", now).await.unwrap();
    uow.publish(user_created(1));
    uow.rollback().await.unwrap();

    t.ctx.events().wait_idle().await;
    tokio::task::yield_now().await;
    assert!(seen(&log).is_empty(), "{:?}", seen(&log));
    assert_eq!(meta::get(t.store.reader(), "k").await.unwrap(), None);
}

#[tokio::test]
async fn a_dropped_unit_of_work_delivers_nothing() {
    let log: Seen = Seen::default();
    let t = TestCtx::with_events(recording_bus(&log)).await;

    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    let now = uow.now();
    meta::set(uow.tx(), "k", "v", now).await.unwrap();
    uow.publish(user_created(1));
    drop(uow);

    // The writer is free again (the transaction was rolled back) and nothing was delivered.
    let next = t.ctx.write(&Actor::System).await.unwrap();
    next.commit().await.unwrap();
    t.ctx.events().wait_idle().await;
    assert!(seen(&log).is_empty(), "{:?}", seen(&log));
    assert_eq!(meta::get(t.store.reader(), "k").await.unwrap(), None);
}

#[tokio::test]
async fn failing_subscribers_do_not_fail_the_publisher() {
    let log: Seen = Seen::default();
    let (a, b, c, d) = (log.clone(), log.clone(), log.clone(), log.clone());
    let (e, f) = (log.clone(), log.clone());
    // Each failing subscriber fails on the first event only and records the others: a failure must not
    // stop the delivery of later events, nor reach the healthy subscribers registered after it.
    let bus = EventBus::builder()
        .inline("inline-error", move |envelope| {
            if user_of(envelope) == 1 {
                return Err("inline subscriber error".into());
            }
            record(&a, "inline-error", envelope);
            Ok(())
        })
        .inline("inline-panic", move |envelope| {
            assert!(user_of(envelope) != 1, "inline subscriber panic");
            record(&b, "inline-panic", envelope);
            Ok(())
        })
        .task("task-error", move |envelope| {
            let c = c.clone();
            async move {
                if user_of(&envelope) == 1 {
                    return Err("task subscriber error".into());
                }
                record(&c, "task-error", &envelope);
                Ok(())
            }
        })
        .task("task-panic", move |envelope| {
            let d = d.clone();
            async move {
                tokio::task::yield_now().await;
                assert!(user_of(&envelope) != 1, "task subscriber panic");
                record(&d, "task-panic", &envelope);
                Ok(())
            }
        })
        .inline("inline-ok", move |envelope| {
            record(&e, "inline-ok", envelope);
            Ok(())
        })
        .task("task-ok", move |envelope| {
            let f = f.clone();
            async move {
                record(&f, "task-ok", &envelope);
                Ok(())
            }
        })
        .build();
    let t = TestCtx::with_events(bus).await;

    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    let now = uow.now();
    meta::set(uow.tx(), "k", "v", now).await.unwrap();
    uow.publish(user_created(1));
    uow.publish(user_created(2));
    uow.commit().await.expect("the publisher succeeds");
    t.ctx.events().wait_idle().await;

    assert_eq!(
        seen(&log),
        [
            ("inline-error", 2),
            ("inline-ok", 1),
            ("inline-ok", 2),
            ("inline-panic", 2),
            ("task-error", 2),
            ("task-ok", 1),
            ("task-ok", 2),
            ("task-panic", 2),
        ]
    );
    assert_eq!(
        meta::get(t.store.reader(), "k").await.unwrap().as_deref(),
        Some("v")
    );
    assert_eq!(t.ctx.events().running_tasks(), 0);
}

#[tokio::test]
async fn wait_idle_waits_for_task_subscribers() {
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let done: Seen = Seen::default();
    let sink = done.clone();
    let bus = EventBus::builder()
        .task("slow", move |envelope| {
            let gate = gate.clone();
            let sink = sink.clone();
            async move {
                gate.notified().await;
                record(&sink, "slow", &envelope);
                Ok(())
            }
        })
        .build();
    let t = TestCtx::with_events(bus).await;

    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    uow.publish(user_created(1));
    uow.commit().await.unwrap();
    assert_eq!(t.ctx.events().running_tasks(), 1);

    let waiter = {
        let events = t.ctx.events().clone();
        tokio::spawn(async move { events.wait_idle().await })
    };
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    // The subscriber cannot finish before the gate opens, so neither can the waiter.
    assert!(!waiter.is_finished());
    assert_eq!(t.ctx.events().running_tasks(), 1);

    release.notify_one();
    waiter.await.unwrap();
    assert_eq!(seen(&done), [("slow", 1)]);
    assert_eq!(t.ctx.events().running_tasks(), 0);
}
