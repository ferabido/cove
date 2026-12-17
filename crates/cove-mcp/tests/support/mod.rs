//! Helpers of the MCP tests. The client is the harness's (`cove_test::McpClient`); this module keeps the
//! result helpers under their old names, a server for a custom registry on a random port, and users and
//! tokens.

#![allow(dead_code)]

pub mod schema_args;

use std::time::Duration;

use cove_core::tokens::{self, CreateToken};
use cove_core::users::{self, CreateUser};
use cove_core::{Actor, Ctx, Scopes};
use cove_mcp::{Mcp, McpConfig, Registry};
pub use cove_test::McpClient as Client;
#[allow(unused_imports)]
pub use cove_test::mcp::{error_of as error, structured as ok, text};
use tokio::task::JoinHandle;

/// Connects to the MCP endpoint at `url`, with a bearer token when given.
pub async fn connect(url: &str, token: Option<&str>) -> Client {
    Client::connect(url, token).await
}

/// Connects, returning the error as text.
pub async fn try_connect(url: &str, token: Option<&str>) -> Result<Client, String> {
    Client::try_connect(url, token).await
}

/// A server for `mcp` on 127.0.0.1 with a random port; returns the URL of its endpoint.
pub async fn serve(mcp: &Mcp) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = mcp.router();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}{}", cove_mcp::MCP_PATH), task)
}

/// An MCP server of `registry` on the services `ctx`, with a call timeout.
pub fn mcp_with(ctx: &Ctx, registry: Registry, call_timeout: Duration) -> Mcp {
    let mut config = McpConfig::new("http://127.0.0.1:1");
    config.call_timeout = call_timeout;
    Mcp::builder(ctx.clone(), config).registry(registry).build()
}

/// Creates a user (an administrator when `admin`).
pub async fn create_user(ctx: &Ctx, name: &str, display_name: Option<&str>, admin: bool) {
    users::create_user(
        ctx,
        &Actor::System,
        CreateUser {
            name: name.to_owned(),
            email: format!("{name}@example.org"),
            display_name: display_name.map(str::to_owned),
            is_admin: admin,
            ..CreateUser::default()
        },
    )
    .await
    .expect("create a user");
}

/// Creates a token of `user` with `scopes` (like `read:user`); returns its value.
pub async fn create_token(ctx: &Ctx, user: &str, scopes: &str) -> String {
    let created = tokens::create_token(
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
    .expect("create a token");
    created.secret.expose().to_owned()
}

pub mod raw;
