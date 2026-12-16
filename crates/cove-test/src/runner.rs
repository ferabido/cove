//! A fake Actions runner (E22.1): speaks the runner protocol of Gitea's `act_runner` against a
//! [`TestServer`] over HTTP, with the messages of `cove_core::actions::proto`. Tests use it instead of a
//! real `act_runner` (no container, no network): the protocol is the contract.

use cove_core::actions::proto::{
    self, RunnerRequest, decode_fetch_response, decode_runner_response, decode_update_log_response,
    decode_update_task_response,
};
use cove_core::actions::runners::RegisterRunner;
use cove_core::actions::tasks::{FetchedTask, LogUpload, TaskReport, TaskUpdated};

use crate::{TestClient, TestResponse, TestServer};

/// A runner as `act_runner` is: it registers once and then calls with its uuid and secret.
#[derive(Clone, Debug)]
pub struct FakeRunner {
    client: TestClient,
    /// The public identity the server gave.
    pub uuid: String,
    /// The secret the server gave.
    pub token: String,
    /// The id the server gave.
    pub id: i64,
}

/// What a call gave back.
#[derive(Clone, Debug)]
pub struct RawCall {
    /// The HTTP response.
    pub response: TestResponse,
}

impl FakeRunner {
    /// Sends one call without a runner identity (or with the headers given).
    pub async fn raw(
        client: &TestClient,
        method: &str,
        request: &RunnerRequest,
        headers: &[(&str, &str)],
    ) -> TestResponse {
        let mut builder = client
            .reqwest()
            .post(client.url(&format!("{}/{method}", cove_transport::runner::PATH)))
            .header("content-type", "application/proto")
            .header("connect-protocol-version", "1")
            .body(request.encode());
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        client.send(builder).await
    }

    /// Registers a runner with a registration token.
    pub async fn register(
        server: &TestServer,
        registration_token: &str,
        name: &str,
        labels: &[&str],
    ) -> Result<FakeRunner, TestResponse> {
        let client = server.client();
        let request = RunnerRequest::Register(RegisterRunner {
            name: name.to_owned(),
            token: registration_token.to_owned(),
            version: "v0.2.11".to_owned(),
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
            ..Default::default()
        });
        let response = Self::raw(&client, "Register", &request, &[]).await;
        if response.status() != 200 {
            return Err(response);
        }
        let runner = decode_runner_response(response.body()).expect("a Register answer");
        Ok(FakeRunner {
            client,
            uuid: runner.uuid,
            token: runner.token,
            id: runner.id,
        })
    }

    async fn call(&self, method: &str, request: &RunnerRequest) -> TestResponse {
        Self::raw(
            &self.client,
            method,
            request,
            &[
                ("x-runner-uuid", &self.uuid),
                ("x-runner-token", &self.token),
                ("x-runner-version", "v0.2.11"),
            ],
        )
        .await
    }

    /// `Declare`: the labels the runner offers.
    pub async fn declare(&self, labels: &[&str]) -> TestResponse {
        let labels = labels.iter().map(|l| (*l).to_owned()).collect();
        self.call(
            "Declare",
            &RunnerRequest::Declare("v0.2.11".to_owned(), labels, Vec::new()),
        )
        .await
    }

    /// `FetchTask`; panics unless the server answers 200.
    pub async fn fetch_task(&self, known_version: i64) -> FetchedTask {
        let response = self
            .call("FetchTask", &RunnerRequest::FetchTask(known_version))
            .await;
        response.assert_status(200);
        decode_fetch_response(response.body()).expect("a FetchTask answer")
    }

    /// `UpdateTask`; panics unless the server answers 200.
    pub async fn update_task(&self, report: TaskReport) -> TaskUpdated {
        let response = self.call("UpdateTask", &RunnerRequest::UpdateTask(report)).await;
        response.assert_status(200);
        decode_update_task_response(response.body()).expect("an UpdateTask answer")
    }

    /// `UpdateTask`, keeping the raw response.
    pub async fn try_update_task(&self, report: TaskReport) -> TestResponse {
        self.call("UpdateTask", &RunnerRequest::UpdateTask(report)).await
    }

    /// `UpdateLog`; returns the acknowledged index and panics unless the server answers 200.
    pub async fn update_log(&self, upload: LogUpload) -> i64 {
        let response = self.call("UpdateLog", &RunnerRequest::UpdateLog(upload)).await;
        response.assert_status(200);
        decode_update_log_response(response.body()).expect("an UpdateLog answer")
    }

    /// The HTTP client the runner uses.
    pub fn client(&self) -> &TestClient {
        &self.client
    }
}

/// The protocol module, for tests that build messages by hand.
pub use proto::RunnerRequest as Request;
