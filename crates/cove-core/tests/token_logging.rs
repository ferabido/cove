//! The token value never appears in logs (E04.2). Its own test binary: the subscriber is installed
//! globally, so concurrently running tests cannot hide events behind cached callsite interest.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cove_core::tokens::{self, CreateToken, TokenQuery};
use cove_core::users::{self, CreateUser, PasswordParams};
use cove_core::{Actor, Ctx, ManualClock, PageRequest, RepoId, Scopes, Timestamp};
use cove_store::{Store, StoreOptions};
use tracing_subscriber::fmt::MakeWriter;

/// Collects everything the tracing subscriber writes.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;

    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_token_value_never_appears_in_logs() {
    let capture = Capture::default();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(capture.clone())
            .with_ansi(false)
            .finish(),
    )
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(StoreOptions::in_dir(dir.path())).await.unwrap();
    let start = Timestamp::from_unix_millis(1_797_163_200_000);
    let clock = Arc::new(ManualClock::new(start));
    let ctx = Ctx::builder(store)
        .clock(clock.clone())
        .initial_password_params(PasswordParams {
            memory_kib: 64,
            iterations: 1,
            parallelism: 1,
        })
        .build()
        .await
        .unwrap();
    let alice = users::create_user(
        &ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.com".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .id;

    let created = tokens::create_token(
        &ctx,
        &Actor::System,
        CreateToken {
            user: Some(alice.into()),
            name: "logged".into(),
            scopes: Scopes::parse("write:repository,read:user").unwrap(),
            repositories: Some(vec![RepoId::new(1)]),
            expires_at: start.checked_add(Duration::from_secs(60)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let value = created.secret.expose().to_owned();
    let actor = tokens::authenticate_token(&ctx, &value).await.unwrap();
    clock.advance(Duration::from_secs(120));
    let _ = tokens::authenticate_token(&ctx, &value).await; // expired
    let _ = tokens::authenticate_token(&ctx, &format!("{value}x")).await; // malformed
    tokens::list_tokens(&ctx, &actor, TokenQuery::default(), PageRequest::first())
        .await
        .unwrap();
    tokens::revoke_token(&ctx, &Actor::System, created.token.id)
        .await
        .unwrap();
    let _ = tokens::authenticate_token(&ctx, &value).await; // revoked

    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("access token created") && logs.contains("access token revoked"),
        "the subscriber did not capture the services' events: {logs}"
    );
    assert!(!logs.contains(&value), "the token value is in the logs");
    assert!(
        !logs.contains(&value[5..]),
        "the random part of the token value is in the logs"
    );
}
