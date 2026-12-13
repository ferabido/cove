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
    let cells = access_matrix::table().len() * 3 * access_matrix::ACTIONS.len() * 2;
    assert_eq!((report.checked, report.skipped), (cells, 0));
    server.shutdown().await;
}
