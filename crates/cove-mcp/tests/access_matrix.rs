//! The access matrix of repositories (E05.4, E05.5) over MCP: every persona, credential and visibility
//! of `cove_test::access_matrix` through the repository tools. The collaborator tools follow with E05.9;
//! until then those cells are skipped.

use cove_test::TestServer;
use cove_test::access_matrix::{self, McpTransport, World};

#[tokio::test]
async fn mcp_follows_the_access_matrix() {
    let server = TestServer::start().await;
    let world = World::build(&server).await;
    let report = access_matrix::check(&world, &mut McpTransport::new(&server)).await;
    let per_action = access_matrix::table().len() * 3 * 2;
    assert_eq!(report.checked, per_action * 4, "read, list, update, delete");
    assert_eq!(report.skipped, per_action * 2, "the collaborator tools (E05.9)");
    server.shutdown().await;
}
