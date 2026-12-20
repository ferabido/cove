//! Helpers of the API tests: a server with users, tokens and an organization, and a client that sends
//! requests by operation (method and path template of Gitea's description).

#![allow(dead_code)]

use cove_core::orgs::{self, CreateOrganization};
use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser, Password};
use cove_core::{Actor, Ctx, Scopes};
use cove_test::contract::{Case, Contract};
use cove_test::{TestClient, TestResponse, TestServer};
use serde_json::Value;

/// The password of every test user.
pub const PASSWORD: &str = "correct horse battery staple 42";

/// How a request authenticates.
#[derive(Clone, Copy, Debug)]
pub enum Auth<'a> {
    /// No credentials.
    None,
    /// `Authorization: token <value>`.
    Token(&'a str),
    /// `Authorization: Bearer <value>`.
    Bearer(&'a str),
    /// `Authorization: Basic` with the user and password.
    Basic(&'a str, &'a str),
}

/// Creates a user with the test password.
pub async fn create_user(ctx: &Ctx, name: &str, admin: bool) {
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.org"),
            display_name: Some(format!("{} Tester", name.to_uppercase())),
            is_admin: admin,
            password: Some(Password::new(PASSWORD)),
        },
    )
    .await
    .expect("create a user");
}

/// Creates a token of `user` with `scopes`; returns its value.
pub async fn create_token(ctx: &Ctx, user: &str, scopes: &str) -> String {
    tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(user.into()),
            name: format!("test-{scopes}"),
            scopes: Scopes::parse(scopes).expect("scopes"),
            ..CreateToken::default()
        },
    )
    .await
    .expect("create a token")
    .secret
    .expose()
    .to_owned()
}

/// A server with `root` (administrator), `alice`, `bob` and the organization `acme` (owner alice).
pub struct World {
    pub server: TestServer,
    pub client: TestClient,
    pub contract: Contract,
    pub root: String,
    pub alice: String,
    /// A token of alice that may only read repositories.
    pub alice_read: String,
    pub bob: String,
}

impl World {
    pub async fn start() -> World {
        let server = TestServer::builder()
            .settings(|s| {
                // The mirror tests import from a second server on this machine.
                s.webhooks.allowed_hosts = vec!["127.0.0.1".into()];
                s.jobs.poll_interval_ms = 50;
            })
            .start()
            .await;
        let ctx = server.services().clone();
        for (name, admin) in [("root", true), ("alice", false), ("bob", false)] {
            create_user(&ctx, name, admin).await;
        }
        orgs::create_organization(
            &ctx,
            &Actor::System,
            CreateOrganization {
                owner: Some("alice".into()),
                name: "acme".to_owned(),
                ..CreateOrganization::default()
            },
        )
        .await
        .expect("create an organization");
        World {
            client: server.client(),
            contract: Contract::new(
                serde_json::from_str(cove_api::gitea::SWAGGER_JSON).expect("Gitea's description"),
            ),
            root: create_token(&ctx, "root", "all").await,
            alice: create_token(&ctx, "alice", "all").await,
            alice_read: create_token(&ctx, "alice", "read:repository").await,
            bob: create_token(&ctx, "bob", "all").await,
            server,
        }
    }

    /// A request by operation: `template` is Gitea's path (`/repos/{owner}/{repo}`), `vars` fill its
    /// parameters, `query` is the raw query string. The exchange is checked against the contract.
    #[allow(clippy::too_many_arguments)]
    pub async fn call(
        &mut self,
        method: &str,
        template: &str,
        vars: &[(&str, &str)],
        query: &str,
        body: Option<Value>,
        auth: Auth<'_>,
        case: Case,
    ) -> TestResponse {
        let response = self
            .send(method, template, vars, query, body.as_ref(), auth)
            .await;
        self.contract.check(
            method,
            template,
            body.as_ref(),
            response.status(),
            response.body(),
            &case,
        );
        response
    }

    /// A `multipart/form-data` request with one file field `attachment` (the upload of a file), checked
    /// against the contract like [`World::call`].
    #[allow(clippy::too_many_arguments)]
    pub async fn upload(
        &mut self,
        template: &str,
        vars: &[(&str, &str)],
        query: &str,
        file_name: &str,
        content: &[u8],
        auth: Auth<'_>,
    ) -> TestResponse {
        let mut path = format!("/api/v1{template}");
        for (name, value) in vars {
            path = path.replace(&format!("{{{name}}}"), &encode(value));
        }
        if !query.is_empty() {
            path.push('?');
            path.push_str(query);
        }
        let boundary = "FERABIDOCOVEBOUNDARY";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(content);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let mut request = self
            .client
            .reqwest()
            .post(self.client.url(&path))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body);
        if let Auth::Token(value) = auth {
            request = request.header("authorization", format!("token {value}"));
        }
        let response = self.client.send(request).await;
        self.contract.check(
            "POST",
            template,
            None,
            response.status(),
            response.body(),
            &Case::default(),
        );
        response
    }

    /// [`World::call`] with the default case and the status the caller expects (asserted).
    #[allow(clippy::too_many_arguments)]
    pub async fn expect(
        &mut self,
        status: u16,
        method: &str,
        template: &str,
        vars: &[(&str, &str)],
        query: &str,
        body: Option<Value>,
        auth: Auth<'_>,
    ) -> TestResponse {
        let response = self
            .call(method, template, vars, query, body, auth, Case::default())
            .await;
        assert_eq!(
            response.status(),
            status,
            "{method} {template} {vars:?}: {}",
            response.text()
        );
        response
    }

    /// The same without the contract check (for requests that test the framework, not an operation).
    pub async fn send(
        &self,
        method: &str,
        template: &str,
        vars: &[(&str, &str)],
        query: &str,
        body: Option<&Value>,
        auth: Auth<'_>,
    ) -> TestResponse {
        let mut path = format!("/api/v1{template}");
        for (name, value) in vars {
            let encoded: Vec<String> = value.split('/').map(encode).collect();
            path = path.replace(&format!("{{{name}}}"), &encoded.join("/"));
        }
        assert!(!path.contains('{'), "unfilled parameter in {path}");
        if !query.is_empty() {
            path.push('?');
            path.push_str(query);
        }
        let mut request = self
            .client
            .reqwest()
            .request(method.parse().expect("method"), self.client.url(&path));
        request = match auth {
            Auth::None => request,
            Auth::Token(value) => request.header("authorization", format!("token {value}")),
            Auth::Bearer(value) => request.bearer_auth(value),
            Auth::Basic(user, password) => request.basic_auth(user, Some(password)),
        };
        if let Some(body) = body {
            request = request.json(body);
        }
        self.client.send(request).await
    }
}

fn encode(segment: &str) -> String {
    let mut out = String::new();
    for byte in segment.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The JSON body of a response.
#[track_caller]
pub fn body(response: &TestResponse) -> Value {
    serde_json::from_slice(response.body()).unwrap_or_else(|e| panic!("not JSON ({e}): {}", response.text()))
}
