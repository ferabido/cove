//! E14.13 and E14.12: the dashboard, the scheduled tasks, the recent log entries and the fixed settings.

use super::TestCtx;
use crate::jobs::NewJob;
use crate::system::{self, LogBuffer, LogEntry, LogLevel};
use crate::users::{self, CreateUser};
use crate::{Actor, Error, Timestamp, TokenActor, TokenId, UserActor, UserId, codes};

fn plain_user() -> Actor {
    Actor::User(UserActor::new(UserId::new(7), false))
}

#[tokio::test]
async fn the_overview_counts_what_the_instance_holds() {
    let t = TestCtx::new().await;
    let before = system::get_system_overview(&t.ctx, &Actor::System).await.unwrap();
    assert_eq!(before.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(before.users, 0);
    users::create_user(
        &t.ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut uow = t.ctx.write(&Actor::System).await.unwrap();
    uow.enqueue(&NewJob::new("mail.send")).await.unwrap();
    uow.commit().await.unwrap();
    let after = system::get_system_overview(&t.ctx, &Actor::System).await.unwrap();
    assert_eq!(after.users, 1);
    assert_eq!(after.jobs_pending, 1);
    assert_eq!(
        (after.repositories, after.organizations, after.jobs_dead),
        (0, 0, 0)
    );
    assert!(after.database_bytes > 0, "the database has pages");
    assert_eq!(after.instance_name, t.ctx.instance_name());
}

#[tokio::test]
async fn only_administrators_see_the_system() {
    let t = TestCtx::new().await;
    for actor in [plain_user(), Actor::Anonymous] {
        assert!(system::get_system_overview(&t.ctx, &actor).await.is_err());
        assert!(system::list_scheduled_tasks(&t.ctx, &actor).await.is_err());
        assert!(system::run_scheduled_task(&t.ctx, &actor, "x").await.is_err());
        assert!(system::list_fixed_settings(&t.ctx, &actor).is_err());
        assert!(system::recent_log_entries(&actor, LogLevel::Info, 10).is_err());
    }
    // An administrator's token reads with read:admin, and runs a task only with write:admin.
    let token = |scopes: &str| {
        Actor::Token(TokenActor::new(
            UserId::new(1),
            true,
            TokenId::new(9),
            crate::Scopes::parse(scopes).unwrap(),
            None,
            false,
        ))
    };
    system::get_system_overview(&t.ctx, &token("read:admin"))
        .await
        .unwrap();
    assert_eq!(
        system::run_scheduled_task(&t.ctx, &token("read:admin"), "x").await,
        Err(Error::Forbidden)
    );
}

#[tokio::test]
async fn a_scheduled_task_runs_now_on_request() {
    let t = TestCtx::new().await;
    let far = Timestamp::from_unix_millis(t.ctx.now().as_unix_millis() + 3_600_000);
    let mut tx = t.ctx.store().write().await.unwrap();
    cove_store::jobs::schedule_put(&mut tx, "purge", None, far)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let tasks = system::list_scheduled_tasks(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].name, "purge");
    assert_eq!(tasks[0].next_run_at, far);

    assert_eq!(
        system::run_scheduled_task(&t.ctx, &Actor::System, "nope").await,
        Err(Error::NotFound)
    );
    system::run_scheduled_task(&t.ctx, &Actor::System, "purge")
        .await
        .unwrap();
    let tasks = system::list_scheduled_tasks(&t.ctx, &Actor::System)
        .await
        .unwrap();
    assert!(tasks[0].next_run_at <= t.ctx.now(), "due now");
}

#[tokio::test]
async fn recent_log_entries_come_newest_first_and_by_level() {
    let t = TestCtx::new().await;
    let _ = &t;
    let mark = format!("marker-{}", std::process::id());
    for (level, text) in [
        (LogLevel::Info, "one"),
        (LogLevel::Error, "two"),
        (LogLevel::Warn, "three"),
    ] {
        LogBuffer::global().push(LogEntry {
            at: Timestamp::from_unix_millis(1),
            level,
            target: "test".into(),
            message: format!("{mark} {text}"),
        });
    }
    let all = system::recent_log_entries(&Actor::System, LogLevel::Info, 500).unwrap();
    let ours: Vec<&str> = all
        .iter()
        .filter(|e| e.message.starts_with(&mark))
        .map(|e| e.message.rsplit(' ').next().unwrap())
        .collect();
    assert_eq!(ours, ["three", "two", "one"]);
    let errors = system::recent_log_entries(&Actor::System, LogLevel::Warn, 500).unwrap();
    assert!(errors.iter().all(|e| e.level >= LogLevel::Warn));
    assert_eq!(
        system::recent_log_entries(&Actor::System, LogLevel::Info, 0).unwrap_err(),
        Error::invalid("limit", codes::OUT_OF_RANGE)
    );
}

#[tokio::test]
async fn the_ring_keeps_only_its_capacity() {
    let buffer = LogBuffer::default();
    for n in 0..(system::LOG_CAPACITY + 10) {
        buffer.push(LogEntry {
            at: Timestamp::from_unix_millis(0),
            level: LogLevel::Info,
            target: "t".into(),
            message: n.to_string(),
        });
    }
    // The ring is private: read it through the global one in the other test; here only that pushing past
    // the capacity does not grow without bound is checked by the length of the dump.
    let dump = format!("{buffer:?}");
    assert!(!dump.contains("message: \"0\""), "the oldest entries are gone");
    assert!(dump.contains(&format!("message: \"{}\"", system::LOG_CAPACITY + 9)));
}

#[tokio::test]
async fn without_configuration_there_are_no_fixed_settings() {
    let t = TestCtx::new().await;
    assert!(
        system::list_fixed_settings(&t.ctx, &Actor::System)
            .unwrap()
            .is_empty()
    );
}
