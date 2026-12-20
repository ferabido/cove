//! Test harness: a server inside the test process on a random port with a temporary data directory,
//! clients, fixtures and isolation from the machine's git configuration (E24.1, docs/dev/testing.md).
//!
//! ```no_run
//! use cove_test::TestServer;
//!
//! # async fn example() {
//! let server = TestServer::start().await;
//! let client = server.client();
//! let (response, queries) = server.count_queries(client.get("/healthz")).await;
//! response.assert_status(200);
//! assert_eq!(response.text(), "ok\n");
//! assert_eq!(queries, 0);
//! server.assert_no_child_processes();
//! server.shutdown().await;
//! # }
//! ```
//!
//! | Need | Use |
//! |---|---|
//! | A server | [`TestServer::start`], [`TestServer::builder`] |
//! | State through the services | [`TestServer::services`] (the service context, `cove_core::Ctx`) |
//! | Direct database access | [`TestServer::store`] |
//! | HTTP | [`TestServer::client`] → [`TestClient`], [`TestResponse`], CSRF in [`csrf`] |
//! | An MCP client | [`TestServer::mcp`] → [`McpClient`] |
//! | HTML assertions | [`Page`] |
//! | git and ferabido clients | [`GitClient::find`], [`FerabidoClient::find`], [`ClientEnv`] |
//! | Repositories with history | [`RepoFixture`] |
//! | Query budgets | [`count_queries`], [`assert_query_budget`], [`TestServer::count_queries`] |
//! | Time, query and size budgets on reference repositories | [`budget::BudgetHarness`], [`mod@reference`] |
//! | Who may do what with a repository, over a transport | [`access_matrix`] |
//! | SSH: the OpenSSH client, a key lookup, an echoing command handler | [`SshClient`], [`StaticKeys`], [`EchoExec`] |
//! | A fake Actions runner (the `act_runner` protocol) | [`FakeRunner`] |
//! | Processes of the server | [`TestServer::assert_no_child_processes`], [`processes`] |

pub mod access_matrix;
pub mod budget;
pub mod clients;
pub mod contract;
pub mod csrf;
pub mod fake_api;
pub mod fixtures;
pub mod html;
pub mod http;
pub mod ldap_server;
pub mod mcp;
pub mod oidc_provider;
pub mod processes;
pub mod reference;
pub mod runner;
pub mod server;
pub mod smtp;
pub mod ssh;

use std::future::Future;

pub use clients::{
    Client, ClientCommand, ClientEnv, ClientOutput, FerabidoClient, GitClient, RunningClient, git_lfs_dir,
    path_with,
};
pub use cove_store::{QueryCounter, count_queries, propagate_query_scope};
pub use fake_api::{Answer, FakeApi};
pub use ferabido_cove::config::{MailSecurity, MailTransport};
pub use fixtures::{FixtureRepo, RepoFixture};
pub use html::Page;
pub use http::{TestClient, TestResponse};
pub use mcp::McpClient;
pub use processes::ChildProcess;
pub use runner::FakeRunner;
pub use server::{EventLog, TestServer, TestServerBuilder};
pub use ssh::{ClientKey, EchoExec, SshClient, SshOutput, StaticKeys};

/// Runs `future`, asserts that it ran at most `budget` queries and returns its output.
///
/// Counts with [`count_queries`]: the queries of the current task and of work wrapped in
/// [`propagate_query_scope`]. For HTTP requests use [`TestServer::count_queries`].
#[track_caller]
pub fn assert_query_budget<F: Future>(budget: u64, future: F) -> impl Future<Output = F::Output> {
    let caller = std::panic::Location::caller();
    async move {
        let (output, queries) = count_queries(future).await;
        assert!(
            queries <= budget,
            "query budget exceeded at {caller}: {queries} queries, budget {budget}"
        );
        output
    }
}
