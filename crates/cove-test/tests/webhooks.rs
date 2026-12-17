//! Webhook delivery of a running server (E12.1): jobs send to a local receiver with a signature, retry
//! after a failure, and a private address is refused unless the settings allow it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cove_core::code_write::{self, CommitFiles, CommitOutcome, ExpectedFile, FileData, FileOp};
use cove_core::hooks::{self, CreateHook, DeliveryState, HookTarget, signature};
use cove_core::repos::{self, CreateRepository, RepoRef, Visibility};
use cove_core::users::{self, CreateUser, UserRef};
use cove_core::{Actor, PageRequest};
use cove_test::TestServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Clone, Debug)]
struct Received {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Received {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A receiver that answers with the next scripted status (200 when the script is empty).
struct Receiver {
    port: u16,
    seen: Arc<Mutex<Vec<Received>>>,
    script: Arc<Mutex<VecDeque<u16>>>,
}

impl Receiver {
    async fn start(script: &[u16]) -> Receiver {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<Received>>> = Arc::default();
        let script: Arc<Mutex<VecDeque<u16>>> = Arc::new(Mutex::new(script.iter().copied().collect()));
        let (s, sc) = (seen.clone(), script.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let (s, sc) = (s.clone(), sc.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head_end, length) = loop {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                            let length = head
                                .lines()
                                .find_map(|l| {
                                    l.strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            break (pos + 4, length);
                        }
                    };
                    while buf.len() < head_end + length {
                        let n = socket.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                    let headers = head
                        .lines()
                        .skip(1)
                        .filter_map(|l| l.split_once(':'))
                        .map(|(n, v)| (n.trim().to_owned(), v.trim().to_owned()))
                        .collect();
                    s.lock().unwrap().push(Received {
                        headers,
                        body: buf[head_end..].to_vec(),
                    });
                    let status = sc.lock().unwrap().pop_front().unwrap_or(200);
                    let reply =
                        format!("HTTP/1.1 {status} X\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
                    let _ = socket.write_all(reply.as_bytes()).await;
                });
            }
        });
        Receiver { port, seen, script }
    }

    fn seen(&self) -> Vec<Received> {
        self.seen.lock().unwrap().clone()
    }
}

async fn wait_for<F: std::future::Future<Output = bool>>(what: &str, mut check: impl FnMut() -> F) {
    for _ in 0..600 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn server(allow: &[&str]) -> TestServer {
    let allow: Vec<String> = allow.iter().map(|s| (*s).to_owned()).collect();
    TestServer::builder()
        .settings(move |s| {
            s.webhooks.allowed_hosts = allow;
            s.jobs.poll_interval_ms = 50;
            s.jobs.backoff_base_secs = 1;
            s.jobs.backoff_max_secs = 1;
        })
        .start()
        .await
}

async fn repo_with_hook(server: &TestServer, url: String) -> (cove_core::RepoId, cove_core::hooks::Hook) {
    let ctx = server.services();
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            visibility: Visibility::Private,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let hook = hooks::create_hook(
        ctx,
        &Actor::System,
        CreateHook {
            target: HookTarget::Repository(RepoRef::Id(repo.id)),
            name: None,
            url,
            content_type: None,
            secret: Some("s3cret".into()),
            authorization_header: None,
            events: vec!["push".into()],
            branch_filter: None,
            active: None,
            format: None,
        },
    )
    .await;
    (repo.id, hook.unwrap())
}

async fn push(server: &TestServer, repo: cove_core::RepoId) {
    let outcome = code_write::commit_files(
        server.services(),
        &Actor::System,
        CommitFiles {
            repo: RepoRef::Id(repo),
            branch: "main".into(),
            create_branch: true,
            start: None,
            expected_tip: None,
            files: vec![FileOp::Write {
                path: "a.txt".into(),
                content: FileData::Text("hello".into()),
                mode: None,
                expect: ExpectedFile::Any,
            }],
            message: "hello".into(),
            signoff: false,
            allow_empty: false,
        },
    )
    .await
    .unwrap();
    assert!(matches!(outcome, CommitOutcome::Committed(_)));
}

async fn deliveries(
    server: &TestServer,
    repo: cove_core::RepoId,
    hook: cove_store::ids::WebhookId,
) -> Vec<hooks::Delivery> {
    hooks::list_deliveries(
        server.services(),
        &Actor::System,
        HookTarget::Repository(RepoRef::Id(repo)),
        hook,
        PageRequest::first().with_limit(50),
    )
    .await
    .unwrap()
    .items
}

#[tokio::test]
async fn a_push_reaches_the_receiver_signed() {
    let receiver = Receiver::start(&[]).await;
    let server = server(&["127.0.0.1"]).await;
    let (repo, hook) = repo_with_hook(&server, format!("http://127.0.0.1:{}/hook", receiver.port)).await;
    push(&server, repo).await;
    wait_for("the delivery", || async { !receiver.seen().is_empty() }).await;
    let got = &receiver.seen()[0];
    assert_eq!(got.header("X-Gitea-Event"), Some("push"));
    assert_eq!(got.header("X-GitHub-Event"), Some("push"));
    assert_eq!(got.header("Content-Type"), Some("application/json"));
    let expected = signature::sha256_hex("s3cret", &got.body);
    assert_eq!(got.header("X-Gitea-Signature"), Some(expected.as_str()));
    assert_eq!(
        got.header("X-Hub-Signature-256"),
        Some(format!("sha256={expected}").as_str())
    );
    let body: serde_json::Value = serde_json::from_slice(&got.body).unwrap();
    assert_eq!(body["ref"], "refs/heads/main");
    assert_eq!(body["repository"]["full_name"], "alice/demo");
    wait_for("the record", || async {
        deliveries(&server, repo, hook.id)
            .await
            .iter()
            .any(|d| d.state == DeliveryState::Succeeded)
    })
    .await;
    server.shutdown().await;
}

#[tokio::test]
async fn a_failing_receiver_is_retried_until_it_answers() {
    let receiver = Receiver::start(&[500, 503]).await;
    let server = server(&["127.0.0.1"]).await;
    let (repo, hook) = repo_with_hook(&server, format!("http://127.0.0.1:{}/hook", receiver.port)).await;
    push(&server, repo).await;
    wait_for("three requests", || async { receiver.seen().len() >= 3 }).await;
    wait_for("the success", || async {
        deliveries(&server, repo, hook.id)
            .await
            .iter()
            .any(|d| d.state == DeliveryState::Succeeded && d.attempts == 3)
    })
    .await;
    assert!(receiver.script.lock().unwrap().is_empty());
    // All three attempts carry the same delivery id.
    let ids: Vec<_> = receiver
        .seen()
        .iter()
        .map(|r| r.header("X-Gitea-Delivery").unwrap().to_owned())
        .collect();
    assert!(ids.windows(2).all(|w| w[0] == w[1]));
    server.shutdown().await;
}

#[tokio::test]
async fn a_private_address_is_refused_without_an_allow_list_entry() {
    let receiver = Receiver::start(&[]).await;
    let server = server(&[]).await;
    let ctx = server.services();
    // Creating a hook for a loopback address is refused up front.
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: "alice".into(),
            email: "alice@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let repo = repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(UserRef::Name("alice".into())),
            name: "demo".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let refused = hooks::create_hook(
        ctx,
        &Actor::System,
        CreateHook {
            target: HookTarget::Repository(RepoRef::Id(repo.id)),
            name: None,
            url: format!("http://127.0.0.1:{}/hook", receiver.port),
            content_type: None,
            secret: None,
            authorization_header: None,
            events: vec!["push".into()],
            branch_filter: None,
            active: None,
            format: None,
        },
    )
    .await;
    assert!(
        matches!(refused, Err(cove_core::Error::Invalid { .. })),
        "{refused:?}"
    );
    // A hook whose URL was stored before the rule applied (here: written straight into the table) is
    // refused again at delivery, permanently.
    let hook = hooks::create_hook(
        ctx,
        &Actor::System,
        CreateHook {
            target: HookTarget::Repository(RepoRef::Id(repo.id)),
            name: None,
            url: "https://example.org/hook".into(),
            content_type: None,
            secret: None,
            authorization_header: None,
            events: vec!["push".into()],
            branch_filter: None,
            active: None,
            format: None,
        },
    )
    .await
    .unwrap();
    let mut tx = server.store().write().await.unwrap();
    let mut row = cove_store::webhooks::get(server.store().reader(), hook.id)
        .await
        .unwrap()
        .unwrap();
    row.url = format!("http://127.0.0.1:{}/hook", receiver.port);
    cove_store::webhooks::update(&mut tx, &row, ctx.now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    push(&server, repo.id).await;
    wait_for("a failed delivery", || async {
        deliveries(&server, repo.id, hook.id)
            .await
            .iter()
            .any(|d| d.state == DeliveryState::Failed)
    })
    .await;
    assert!(receiver.seen().is_empty(), "nothing was sent");
    server.shutdown().await;
}
