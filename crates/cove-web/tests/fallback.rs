//! The fallback of the web router sits outside the CSRF check: a request for a path that is not a page
//! (a switched-off `/mcp`, `/api`) gets 404, not a CSRF 403 (#165).

use cove_test::TestServer;

#[tokio::test]
async fn requests_for_paths_that_are_not_pages_get_404_not_a_csrf_failure() {
    let server = TestServer::start().await;
    let client = server.client();
    // No token, no page: the fallback answers before any CSRF check.
    for path in ["/mcp-gone", "/api/v1/nothing"] {
        let response = client
            .send(
                client
                    .reqwest()
                    .post(client.url(path))
                    .json(&serde_json::json!({})),
            )
            .await;
        assert_eq!(response.status(), 404, "{path}");
    }
    // A page of the UI still refuses a post without the token.
    client
        .post_form("/repo/new", &[("name", "x")])
        .await
        .assert_status(403);
    server.shutdown().await;
}
