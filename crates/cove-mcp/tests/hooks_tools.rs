//! The `hooks` toolset (E12.3, E12.4, E03.13) through an MCP client: webhooks with their deliveries,
//! commit statuses and the event feed.

mod support;

use cove_test::TestServer;
use serde_json::json;
use support::{connect, create_token, create_user};

#[tokio::test]
async fn webhook_tools() {
    let server = TestServer::builder()
        .settings(|s| s.webhooks.allowed_hosts = vec!["127.0.0.1".into()])
        .start()
        .await;
    let ctx = server.services();
    for name in ["owner", "bob"] {
        create_user(ctx, name, None, false).await;
    }
    create_user(ctx, "root", None, true).await;
    let url = server.url("/mcp?toolsets=all");
    let owner = connect(&url, Some(&create_token(ctx, "owner", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;
    let root = connect(&url, Some(&create_token(ctx, "root", "all").await)).await;
    let reader = connect(&url, Some(&create_token(ctx, "owner", "read:repository").await)).await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "private"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();

    let hook = owner
        .call(
            "create_hook",
            json!({
                "repository": id,
                "url": "http://127.0.0.1:9/hook",
                "secret": "s3cret",
                "authorization_header": "Bearer abc",
                "events": ["push", "issues"],
                "name": "ci"
            }),
        )
        .await
        .unwrap();
    assert_eq!(hook["scope"], "repository", "{hook}");
    assert_eq!(hook["has_secret"], true);
    assert_eq!(hook["has_authorization_header"], true);
    assert_eq!(hook["url"]["untrusted"], true);
    assert!(!hook.to_string().contains("s3cret") && !hook.to_string().contains("Bearer"));
    let hook_id = hook["id"].as_i64().unwrap();

    // Exactly one owner; bad URL, unknown event; a stranger finds nothing.
    for bad in [
        json!({"url": "http://127.0.0.1:9/x", "events": []}),
        json!({"repository": id, "url": "ftp://x/", "events": []}),
        json!({"repository": id, "url": "http://127.0.0.1:9/x", "events": ["nope"]}),
    ] {
        assert!(owner.call("create_hook", bad).await.is_err());
    }
    assert!(
        bob.call("get_hook", json!({"repository": id, "hook": hook_id}))
            .await
            .is_err()
    );

    let updated = owner
        .call(
            "update_hook",
            json!({"repository": id, "hook": hook_id, "events": ["*"], "branch_filter": "main", "active": false, "secret": ""}),
        )
        .await
        .unwrap();
    assert_eq!(updated["events"], json!(["*"]));
    assert_eq!(updated["active"], false);
    assert_eq!(updated["has_secret"], false);
    assert_eq!(updated["branch_filter"]["text"], "main");
    let got = reader
        .call("get_hook", json!({"repository": id, "hook": hook_id}))
        .await
        .unwrap();
    assert_eq!(got["id"], hook_id);
    let listed = owner.call("list_hooks", json!({"repository": id})).await.unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);

    // A test delivery, its history and a redelivery. Nothing listens on port 9: the attempts fail.
    let test = owner
        .call("test_hook", json!({"repository": id, "hook": hook_id}))
        .await
        .unwrap();
    assert_eq!(
        (test["event"].as_str(), test["is_test"].clone()),
        (Some("push"), json!(true))
    );
    let delivery_id = test["id"].as_i64().unwrap();
    let list = owner
        .call("list_hook_deliveries", json!({"repository": id, "hook": hook_id}))
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let detail = owner
        .call(
            "get_hook_delivery",
            json!({"repository": id, "hook": hook_id, "delivery": delivery_id}),
        )
        .await
        .unwrap();
    assert!(
        detail["payload"]["text"]
            .as_str()
            .unwrap()
            .contains("refs/heads/")
    );
    let again = owner
        .call(
            "redeliver_hook_delivery",
            json!({"repository": id, "hook": hook_id, "delivery": delivery_id}),
        )
        .await
        .unwrap();
    assert_eq!(again["redelivery_of"], delivery_id);
    assert_ne!(again["id"], delivery_id);

    // Instance hooks: administrators only.
    assert!(
        owner
            .call(
                "create_hook",
                json!({"instance": true, "url": "http://127.0.0.1:9/z", "events": ["push"]})
            )
            .await
            .is_err()
    );
    let system = root
        .call(
            "create_hook",
            json!({"instance": true, "url": "http://127.0.0.1:9/z", "events": ["push"]}),
        )
        .await
        .unwrap();
    assert_eq!(system["scope"], "system");
    root.call(
        "delete_hook",
        json!({"instance": true, "hook": system["id"], "confirm": "http://127.0.0.1:9/z"}),
    )
    .await
    .unwrap();

    // Deleting needs the URL.
    assert!(
        owner
            .call(
                "delete_hook",
                json!({"repository": id, "hook": hook_id, "confirm": "wrong"})
            )
            .await
            .is_err()
    );
    let deleted = owner
        .call(
            "delete_hook",
            json!({"repository": id, "hook": hook_id, "confirm": "http://127.0.0.1:9/hook"}),
        )
        .await
        .unwrap();
    assert_eq!(deleted["id"], hook_id);
    assert!(
        owner
            .call("get_hook", json!({"repository": id, "hook": hook_id}))
            .await
            .is_err()
    );
    server.shutdown().await;
}

#[tokio::test]
async fn status_and_feed_tools() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "owner", None, false).await;
    create_user(ctx, "bob", None, false).await;
    let url = server.url("/mcp?toolsets=all");
    let owner = connect(&url, Some(&create_token(ctx, "owner", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "private"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();

    // Start the feed here, then act.
    let start = owner
        .call("get_event_feed", json!({"from_now": true}))
        .await
        .unwrap();
    assert!(start["items"].as_array().unwrap().is_empty());
    let cursor = start["next_cursor"].as_str().unwrap().to_owned();

    let commit = owner
        .call(
            "commit_files",
            json!({"repository": id, "branch": "main", "message": "first", "files": [
                {"action": "write", "path": "README.md", "content": "# site\n"}]}),
        )
        .await
        .unwrap();
    assert_eq!(commit["status"], "committed");
    owner
        .call("create_issue", json!({"repository": id, "title": "Bug"}))
        .await
        .unwrap();
    owner
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 1, "body": "me too"}),
        )
        .await
        .unwrap();

    let first = owner
        .call("get_event_feed", json!({"cursor": cursor}))
        .await
        .unwrap();
    let kinds: Vec<_> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        kinds,
        ["repository.pushed", "issue.opened", "issue.comment_created"],
        "{first}"
    );
    assert_eq!(first["has_more"], false);
    let next = first["next_cursor"].as_str().unwrap();
    let nothing = owner
        .call("get_event_feed", json!({"cursor": next}))
        .await
        .unwrap();
    assert!(
        nothing["items"].as_array().unwrap().is_empty(),
        "each event exactly once"
    );
    let thread = owner
        .call(
            "get_event_feed",
            json!({"repository": id, "thread": 1, "kinds": ["issue.comment_created"]}),
        )
        .await
        .unwrap();
    assert_eq!(thread["items"].as_array().unwrap().len(), 1);
    // Nobody sees a private repository's events who cannot read it.
    let bobs = bob.call("get_event_feed", json!({})).await.unwrap();
    assert!(bobs["items"].as_array().unwrap().is_empty());

    // Statuses.
    let status = owner
        .call(
            "create_commit_status",
            json!({"repository": id, "revision": "main", "state": "pending", "context": "ci/build",
                   "description": "Building", "target_url": "https://ci.example.org/1"}),
        )
        .await
        .unwrap();
    assert_eq!(status["state"], "pending");
    assert_eq!(status["context"]["text"], "ci/build");
    owner
        .call(
            "create_commit_status",
            json!({"repository": id, "revision": "main", "state": "success", "context": "ci/lint"}),
        )
        .await
        .unwrap();
    let combined = owner
        .call(
            "get_combined_status",
            json!({"repository": id, "revision": "main"}),
        )
        .await
        .unwrap();
    assert_eq!(
        (combined["state"].as_str(), combined["total_count"].clone()),
        (Some("pending"), json!(2))
    );
    owner
        .call(
            "create_commit_status",
            json!({"repository": id, "revision": "main", "state": "success", "context": "ci/build"}),
        )
        .await
        .unwrap();
    let combined = owner
        .call(
            "get_combined_status",
            json!({"repository": id, "revision": "main"}),
        )
        .await
        .unwrap();
    assert_eq!(combined["state"], "success");
    let list = owner
        .call(
            "list_commit_statuses",
            json!({"repository": id, "revision": "main"}),
        )
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    assert!(
        owner
            .call(
                "create_commit_status",
                json!({"repository": id, "revision": "main", "state": "nope"})
            )
            .await
            .is_err()
    );
    assert!(
        bob.call("get_combined_status", json!({"repository": id}))
            .await
            .is_err()
    );

    // The combined status is part of the commit, the branch and the pull request.
    let commit = owner
        .call("get_commit", json!({"repository": id, "rev": "main"}))
        .await
        .unwrap();
    assert_eq!(commit["status"], "success", "{commit}");
    let branches = owner
        .call("list_branches", json!({"repository": id}))
        .await
        .unwrap();
    assert_eq!(branches["items"][0]["status"], "success", "{branches}");
    owner
        .call(
            "commit_files",
            json!({"repository": id, "branch": "fix", "create_branch": true, "start": "main", "message": "fix",
                   "files": [{"action": "write", "path": "b.txt", "content": "b"}]}),
        )
        .await
        .unwrap();
    let pull = owner
        .call(
            "create_pull_request",
            json!({"repository": id, "head": "fix", "title": "Fix"}),
        )
        .await
        .unwrap();
    assert_eq!(pull["checks"], json!({"state": "none", "items": []}));
    let fix = owner
        .call("get_commit", json!({"repository": id, "rev": "fix"}))
        .await
        .unwrap();
    owner
        .call(
            "create_commit_status",
            json!({"repository": id, "revision": fix["id"], "state": "failure", "context": "ci/test"}),
        )
        .await
        .unwrap();
    let pull = owner
        .call(
            "get_pull_request",
            json!({"repository": id, "number": pull["number"]}),
        )
        .await
        .unwrap();
    assert_eq!(pull["checks"]["state"], "failure", "{pull}");
    assert_eq!(pull["checks"]["items"][0]["context"]["text"], "ci/test");
    let statuses = owner
        .call("get_event_feed", json!({"kinds": ["commit_status.changed"]}))
        .await
        .unwrap();
    assert_eq!(statuses["items"].as_array().unwrap().len(), 4);
    server.shutdown().await;
}

#[tokio::test]
#[allow(deprecated)] // resources/subscribe is the legacy request; the server implements it
async fn feed_resources_notify_a_subscriber_about_pushes_and_comments() {
    use cove_test::mcp::rmcp::model::{
        ReadResourceRequestParams, SubscribeRequestParams, UnsubscribeRequestParams,
    };

    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "owner", None, false).await;
    create_user(ctx, "bob", None, false).await;
    let url = server.url("/mcp?toolsets=all");
    let owner = connect(&url, Some(&create_token(ctx, "owner", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "site", "visibility": "private"}),
        )
        .await
        .unwrap();
    let id = repo["id"].as_i64().unwrap();
    owner
        .call("create_issue", json!({"repository": id, "title": "Bug"}))
        .await
        .unwrap();

    let repo_uri = "cove-feed://owner/site";
    let issue_uri = "cove-feed://owner/site/issues/1";
    // Bob cannot see the private repository: the subscription is refused.
    assert!(
        bob.service
            .subscribe(SubscribeRequestParams::new(repo_uri))
            .await
            .is_err()
    );
    // Neither can anyone subscribe to something that is no feed resource or does not exist.
    assert!(
        owner
            .service
            .subscribe(SubscribeRequestParams::new("cove://owner/site/HEAD/"))
            .await
            .is_err()
    );
    assert!(
        owner
            .service
            .subscribe(SubscribeRequestParams::new("cove-feed://owner/site/issues/9"))
            .await
            .is_err()
    );
    owner
        .service
        .subscribe(SubscribeRequestParams::new(issue_uri))
        .await
        .unwrap();
    owner
        .service
        .subscribe(SubscribeRequestParams::new(repo_uri))
        .await
        .unwrap();

    // A comment touches the issue and the repository subscription.
    owner
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 1, "body": "first"}),
        )
        .await
        .unwrap();
    owner.wait_resource_updates(2).await;
    let mut got = owner.resource_updates();
    got.sort();
    assert_eq!(got, [repo_uri, issue_uri], "{got:?}");

    // A push touches the repository only.
    owner
        .call(
            "commit_files",
            json!({"repository": id, "branch": "main", "message": "m", "files": [
                {"action": "write", "path": "a.txt", "content": "x"}]}),
        )
        .await
        .unwrap();
    owner.wait_resource_updates(3).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        owner.resource_updates().len(),
        3,
        "{:?}",
        owner.resource_updates()
    );

    // Reading returns the entries once; the cursor continues after them.
    let read = owner
        .service
        .read_resource(ReadResourceRequestParams::new(repo_uri))
        .await
        .unwrap();
    let text = match &read.contents[0] {
        cove_test::mcp::rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("{other:?}"),
    };
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    let kinds: Vec<_> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        kinds.contains(&"issue.comment_created".to_owned())
            && kinds.contains(&"repository.pushed".to_owned()),
        "{kinds:?}"
    );
    let cursor = body["next_cursor"].as_str().unwrap();
    let again = owner
        .service
        .read_resource(ReadResourceRequestParams::new(format!(
            "{repo_uri}?cursor={cursor}"
        )))
        .await
        .unwrap();
    let text = match &again.contents[0] {
        cove_test::mcp::rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
        other => panic!("{other:?}"),
    };
    let body: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(body["items"].as_array().unwrap().is_empty());
    assert!(
        bob.service
            .read_resource(ReadResourceRequestParams::new(repo_uri))
            .await
            .is_err()
    );

    // After unsubscribing nothing more arrives for the issue.
    owner
        .service
        .unsubscribe(UnsubscribeRequestParams::new(issue_uri))
        .await
        .unwrap();
    owner
        .call(
            "comment_on_issue",
            json!({"repository": id, "number": 1, "body": "second"}),
        )
        .await
        .unwrap();
    owner.wait_resource_updates(4).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(owner.resource_updates().len(), 4);
    assert_eq!(owner.resource_updates()[3], repo_uri);
    server.shutdown().await;
}
