//! The access matrix of repositories (E05.4, E05.5) over MCP: every persona, credential and visibility
//! of `cove_test::access_matrix` through the repository and collaborator tools (E05.9): no cell is skipped.

use cove_test::TestServer;
use cove_test::access_matrix::{self, McpTransport, World};

#[tokio::test]
async fn mcp_follows_the_access_matrix() {
    let server = TestServer::start().await;
    let world = World::build(&server).await;
    let report = access_matrix::check(&world, &mut McpTransport::new(&server)).await;
    let per_action = access_matrix::table().len() * 3 * 2;
    assert_eq!(
        report.checked,
        per_action * 6,
        "read, list, update, delete, list and add collaborators"
    );
    // Fetch and push are the git transports' (crates/cove-test/tests/access_matrix.rs).
    assert_eq!(report.skipped, per_action * 2);
    server.shutdown().await;
}
