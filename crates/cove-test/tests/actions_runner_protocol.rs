//! The runner protocol over HTTP (E22.1): a fake `act_runner` registers, stays online and polls; the
//! Connect error form, the media types and the gzip body.

use std::io::Write;

use cove_core::actions::RunnerScope;
use cove_core::actions::proto::RunnerRequest;
use cove_core::actions::runners::{self, RunnerStatus};
use cove_core::{Actor, PageRequest};
use cove_test::{FakeRunner, TestServer};

async fn registration_token(server: &TestServer) -> String {
    runners::reset_registration_token(server.services(), &Actor::System, RunnerScope::Instance)
        .await
        .unwrap()
        .value
}

#[tokio::test]
async fn a_runner_registers_declares_and_stays_online() {
    let server = TestServer::start().await;
    let token = registration_token(&server).await;
    let runner = FakeRunner::register(&server, &token, "fake", &["ubuntu-latest:docker://node:20"])
        .await
        .expect("registers");
    assert_eq!(runner.uuid.len(), 36);
    assert_eq!(runner.token.len(), 40);

    runner
        .declare(&["ubuntu-latest:docker://node:20", "self-hosted"])
        .await
        .assert_status(200);
    // It polls; there is nothing to do yet, and the server tells the version of the tasks it knows.
    let first = runner.fetch_task(0).await;
    assert!(first.task.is_none());
    assert!(first.tasks_version > 0);
    let again = runner.fetch_task(first.tasks_version).await;
    assert_eq!(again.tasks_version, first.tasks_version);

    let listed = runners::list_runners(
        server.services(),
        &Actor::System,
        RunnerScope::Instance,
        PageRequest::first(),
    )
    .await
    .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].status, RunnerStatus::Idle);
    assert_eq!(
        listed.items[0].labels.len(),
        2,
        "the declared labels replaced the registered ones"
    );
    assert_eq!(listed.items[0].version, "v0.2.11");
    server.assert_no_child_processes();
    server.shutdown().await;
}

#[tokio::test]
async fn failures_have_the_connect_form_and_leak_nothing() {
    let server = TestServer::start().await;
    let token = registration_token(&server).await;
    let client = server.client();

    // A wrong registration token.
    let wrong = FakeRunner::register(&server, "nope", "x", &[]).await.unwrap_err();
    wrong.assert_status(401);
    assert_eq!(wrong.header("content-type"), Some("application/json"));
    assert_eq!(wrong.json::<serde_json::Value>()["code"], "unauthenticated");

    // A call without identity, with a wrong secret, and one for a method that does not exist.
    let fetch = RunnerRequest::FetchTask(0);
    FakeRunner::raw(&client, "FetchTask", &fetch, &[])
        .await
        .assert_status(401);
    let runner = FakeRunner::register(&server, &token, "fake", &[]).await.unwrap();
    FakeRunner::raw(
        &client,
        "FetchTask",
        &fetch,
        &[("x-runner-uuid", &runner.uuid), ("x-runner-token", "wrong")],
    )
    .await
    .assert_status(401);
    let missing = FakeRunner::raw(
        &client,
        "Nope",
        &fetch,
        &[("x-runner-uuid", &runner.uuid), ("x-runner-token", &runner.token)],
    )
    .await;
    missing.assert_status(404);
    assert_eq!(missing.json::<serde_json::Value>()["code"], "not_found");

    // A task the runner does not know.
    let report = cove_core::actions::tasks::TaskReport {
        id: 999,
        ..Default::default()
    };
    runner.try_update_task(report).await.assert_status(404);

    // A body that is no message; JSON is not spoken; an unknown compression is refused.
    let bad = client
        .send(
            client
                .reqwest()
                .post(client.url("/api/actions/runner.v1.RunnerService/Register"))
                .header("content-type", "application/proto")
                .body(vec![0x0a, 0xff]),
        )
        .await;
    bad.assert_status(400);
    let json = client
        .send(
            client
                .reqwest()
                .post(client.url("/api/actions/runner.v1.RunnerService/FetchTask"))
                .header("content-type", "application/json")
                .body("{}"),
        )
        .await;
    json.assert_status(415);
    let br = client
        .send(
            client
                .reqwest()
                .post(client.url("/api/actions/runner.v1.RunnerService/FetchTask"))
                .header("content-type", "application/proto")
                .header("content-encoding", "br")
                .body(Vec::new()),
        )
        .await;
    br.assert_status(415);
    server.shutdown().await;
}

#[tokio::test]
async fn a_gzip_compressed_request_is_understood() {
    let server = TestServer::start().await;
    let token = registration_token(&server).await;
    let client = server.client();
    let runner = FakeRunner::register(&server, &token, "fake", &[]).await.unwrap();
    let mut gz = flate2_like::encoder();
    gz.write_all(&RunnerRequest::FetchTask(0).encode()).unwrap();
    let body = gz.finish().unwrap();
    let response = client
        .send(
            client
                .reqwest()
                .post(client.url("/api/actions/runner.v1.RunnerService/FetchTask"))
                .header("content-type", "application/proto")
                .header("content-encoding", "gzip")
                .header("x-runner-uuid", &runner.uuid)
                .header("x-runner-token", &runner.token)
                .body(body),
        )
        .await;
    response.assert_status(200);
    server.shutdown().await;
}

mod flate2_like {
    pub fn encoder() -> flate2::write::GzEncoder<Vec<u8>> {
        flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast())
    }
}

/// The runner pings the instance before it registers (`ping.v1.PingService/Ping`, no identity): the
/// answer is the greeting of Gitea's service. Without the route a real runner refuses to register.
#[tokio::test]
async fn the_ping_before_registration_is_answered() {
    let server = TestServer::start().await;
    let client = server.client();
    // PingRequest { data = "act_runner" } as protobuf: field 1, length-delimited.
    let mut body = vec![0x0a, 10];
    body.extend_from_slice(b"act_runner");
    let response = client
        .send(
            client
                .reqwest()
                .post(client.url(cove_transport::runner::PING_PATH))
                .header("content-type", "application/proto")
                .body(body),
        )
        .await;
    response.assert_status(200);
    let mut expected = vec![0x0a, 18];
    expected.extend_from_slice(b"Hello, act_runner!");
    assert_eq!(response.body(), expected.as_slice());
    let json = client
        .send(
            client
                .reqwest()
                .post(client.url(cove_transport::runner::PING_PATH))
                .header("content-type", "application/json")
                .body("{}"),
        )
        .await;
    json.assert_status(415);
    server.shutdown().await;
}
