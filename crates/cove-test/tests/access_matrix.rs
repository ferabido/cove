//! The access matrix of repositories (E05.4, E05.5) over the services themselves: the reference the
//! other transports are held to (MCP: `crates/cove-mcp/tests/access_matrix.rs`).

use cove_test::TestServer;
use cove_test::access_matrix::{self, ServiceTransport, World};

#[tokio::test]
async fn the_services_follow_the_access_matrix() {
    let server = TestServer::start().await;
    let world = World::build(&server).await;
    let report = access_matrix::check(&world, &mut ServiceTransport).await;
    // Every cell, both with and without "require sign-in".
    // The git actions belong to the git transports (the same file).
    let per_action = access_matrix::table().len() * 3 * 2;
    assert_eq!((report.checked, report.skipped), (per_action * 6, per_action * 2));
    server.shutdown().await;
}

/// Git over smart HTTP (E06.6): fetch and push for every persona, credential and visibility.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_over_http_follows_the_access_matrix() {
    let server = TestServer::start().await;
    let Some(mut transport) = access_matrix::GitHttpTransport::new(&server) else {
        return;
    };
    let world = World::build(&server).await;
    let report = access_matrix::check(&world, &mut transport).await;
    let per_action = access_matrix::table().len() * 3 * 2;
    assert_eq!((report.checked, report.skipped), (per_action * 2, per_action * 6));
    server.assert_no_child_processes();
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn git_over_ssh_follows_the_access_matrix() {
    let server = TestServer::start().await;
    let Some(mut transport) = access_matrix::GitSshTransport::new(&server) else {
        return;
    };
    let world = World::build(&server).await;
    let report = access_matrix::check(&world, &mut transport).await;
    // Only rows of users with their own key exist over SSH: no anonymous visitors, no tokens. Each is
    // checked for fetch and push, on three visibilities, without and with "require sign-in".
    let user_rows = access_matrix::table()
        .iter()
        .filter(|row| {
            row.who.persona != access_matrix::Persona::Anonymous
                && matches!(row.who.credential, access_matrix::Credential::User)
        })
        .count();
    assert_eq!(report.checked, user_rows * 3 * 2 * 2);
    assert!(report.skipped > 0);
    server.assert_no_child_processes();
    server.shutdown().await;
}
