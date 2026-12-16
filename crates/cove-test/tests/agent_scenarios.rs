//! Agent workflow scenarios through MCP only (E24.6): the acceptance test of "MCP first". After the
//! administrator's bootstrap token exists (the one step the server hands out of band), everything below is
//! a tool call: nothing needs a browser, a git client or a service call.

use cove_core::Actor;
use cove_core::users::{self, CreateUser};
use cove_test::{McpClient, TestServer};
use serde_json::{Value, json};

async fn token_for(admin: &McpClient, user: &str) -> String {
    admin
        .call(
            "create_token",
            json!({"name": "agent", "scopes": ["all"], "user": user}),
        )
        .await
        .unwrap()["secret"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn code(error: &Value) -> &str {
    error["conflict"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn an_agent_team_ships_a_change_through_a_protected_branch() {
    let server = TestServer::start().await;
    // The bootstrap: the first administrator and the token the server prints once.
    let created = users::bootstrap_admin(
        server.services(),
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let root_token = created
        .token
        .expect("a bootstrap token")
        .secret
        .expose()
        .to_owned();
    let url = server.url("/mcp?toolsets=all");
    let root = McpClient::connect(&url, Some(&root_token)).await;

    // People: a developer and a reviewer, with their own tokens.
    for (name, email) in [("dev", "dev@example.org"), ("rev", "rev@example.org")] {
        root.call("create_user", json!({"name": name, "email": email}))
            .await
            .unwrap();
    }
    let dev = McpClient::connect(&url, Some(&token_for(&root, "dev").await)).await;
    let rev = McpClient::connect(&url, Some(&token_for(&root, "rev").await)).await;

    // Organization and team.
    root.call("create_organization", json!({"name": "acme"}))
        .await
        .unwrap();
    root.call(
        "create_team",
        json!({"organization": "acme", "name": "devs", "role": "write"}),
    )
    .await
    .unwrap();
    for user in ["dev", "rev"] {
        root.call(
            "add_team_member",
            json!({"team": {"organization": "acme", "name": "devs"}, "user": user}),
        )
        .await
        .unwrap();
    }

    // Repository, first commit, team access.
    let created = root
        .call(
            "create_repository",
            json!({"name": "app", "owner": "acme", "visibility": "private"}),
        )
        .await
        .unwrap();
    let repo = json!(created["id"].as_i64().unwrap());
    root.call(
        "add_team_repository",
        json!({"repository": repo, "team": {"organization": "acme", "name": "devs"}}),
    )
    .await
    .unwrap();
    root.call(
        "commit_files",
        json!({"repository": repo, "branch": "main", "message": "Start",
               "files": [{"action": "write", "path": "README.md", "content": "# app\n"}]}),
    )
    .await
    .unwrap();

    // The rule: main takes pull requests only, one approval and a green ci/* check; the team may
    // not push directly.
    root.call(
        "create_protection_rule",
        json!({"repository": repo, "kind": "branch", "pattern": "main", "require_pull_request": true,
               "required_approvals": 1, "required_contexts": ["ci/*"]}),
    )
    .await
    .unwrap();

    // An issue to close, and the change on a branch.
    let issue = dev
        .call(
            "create_issue",
            json!({"repository": repo, "title": "Greeting is missing"}),
        )
        .await
        .unwrap();
    let number = issue["number"].as_i64().unwrap();
    let direct = dev
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "Straight to main",
                   "files": [{"action": "write", "path": "x.txt", "content": "x\n"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&direct), "pull_request_required", "{direct}");
    dev.call(
        "commit_files",
        json!({"repository": repo, "branch": "greeting", "create_branch": true, "start": "main",
               "message": "Add a greeting", "files": [{"action": "write", "path": "hello.txt", "content": "hello\n"}]}),
    )
    .await
    .unwrap();
    let pull = dev
        .call(
            "create_pull_request",
            json!({"repository": repo, "head": "greeting", "title": "Greeting",
                   "body": format!("Fixes #{number}")}),
        )
        .await
        .unwrap();
    let pr = pull["number"].as_i64().unwrap();
    let merge = json!({"repository": repo, "number": pr, "confirm": format!("acme/app#{pr}")});

    // Refused: no approval, no status. The blockers say what is missing, before any attempt.
    let detail = dev
        .call("get_pull_request", json!({"repository": repo, "number": pr}))
        .await
        .unwrap();
    let blockers: Vec<&str> = detail["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["code"].as_str().unwrap())
        .collect();
    assert_eq!(blockers, ["approvals_required", "status_missing"]);
    let refused = dev.call("merge_pull_request", merge.clone()).await.unwrap_err();
    assert_eq!(code(&refused), "approvals_required", "{refused}");

    // Review and status.
    rev.call(
        "submit_review",
        json!({"repository": repo, "number": pr, "verdict": "approve", "body": "Looks fine"}),
    )
    .await
    .unwrap();
    let refused = dev.call("merge_pull_request", merge.clone()).await.unwrap_err();
    assert_eq!(code(&refused), "status_missing", "{refused}");
    dev.call(
        "create_commit_status",
        json!({"repository": repo, "revision": "greeting", "state": "pending", "context": "ci/build"}),
    )
    .await
    .unwrap();
    let refused = dev.call("merge_pull_request", merge.clone()).await.unwrap_err();
    assert_eq!(code(&refused), "status_pending", "{refused}");
    dev.call(
        "create_commit_status",
        json!({"repository": repo, "revision": "greeting", "state": "success", "context": "ci/build"}),
    )
    .await
    .unwrap();
    let combined = dev
        .call(
            "get_combined_status",
            json!({"repository": repo, "revision": "greeting"}),
        )
        .await
        .unwrap();
    assert_eq!(combined["state"], "success", "{combined}");

    // The merge goes through; the pull request merged, the issue closed by "Fixes #n".
    let merged = dev.call("merge_pull_request", merge).await.unwrap();
    assert_eq!(merged["status"], "merged", "{merged}");
    let closed = dev
        .call("get_issue", json!({"repository": repo, "number": number}))
        .await
        .unwrap();
    assert_eq!(closed["state"], "closed", "{closed}");
    let file = dev
        .call(
            "read_file",
            json!({"repository": repo, "rev": "main", "path": "hello.txt"}),
        )
        .await
        .unwrap();
    assert!(file.to_string().contains("hello"), "{file}");

    for client in [root, dev, rev] {
        client.close().await;
    }
    server.shutdown().await;
}

#[tokio::test]
async fn a_team_on_the_push_list_may_push_and_the_rest_may_not() {
    let server = TestServer::start().await;
    let created = users::bootstrap_admin(
        server.services(),
        &Actor::System,
        CreateUser {
            name: "root".into(),
            email: "root@example.org".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let url = server.url("/mcp?toolsets=all");
    let root = McpClient::connect(&url, Some(created.token.unwrap().secret.expose())).await;
    for (name, email) in [("rel", "rel@example.org"), ("dev", "dev@example.org")] {
        root.call("create_user", json!({"name": name, "email": email}))
            .await
            .unwrap();
    }
    root.call("create_organization", json!({"name": "acme"}))
        .await
        .unwrap();
    for (team, user) in [("release", "rel"), ("devs", "dev")] {
        root.call(
            "create_team",
            json!({"organization": "acme", "name": team, "role": "write"}),
        )
        .await
        .unwrap();
        root.call(
            "add_team_member",
            json!({"team": {"organization": "acme", "name": team}, "user": user}),
        )
        .await
        .unwrap();
    }
    let repo = json!(
        root.call("create_repository", json!({"name": "app", "owner": "acme"}))
            .await
            .unwrap()["id"]
            .as_i64()
            .unwrap()
    );
    for team in ["release", "devs"] {
        root.call(
            "add_team_repository",
            json!({"repository": repo, "team": {"organization": "acme", "name": team}}),
        )
        .await
        .unwrap();
    }
    root.call(
        "commit_files",
        json!({"repository": repo, "branch": "main", "message": "Start",
               "files": [{"action": "write", "path": "a.txt", "content": "a\n"}]}),
    )
    .await
    .unwrap();
    root.call(
        "create_protection_rule",
        json!({"repository": repo, "kind": "branch", "pattern": "main", "restrict_push": true,
               "push_allow": {"teams": ["release"]}}),
    )
    .await
    .unwrap();
    root.call(
        "create_protection_rule",
        json!({"repository": repo, "kind": "tag", "pattern": "v*", "push_allow": {"teams": ["release"]}}),
    )
    .await
    .unwrap();

    let rel = McpClient::connect(&url, Some(&token_for(&root, "rel").await)).await;
    let dev = McpClient::connect(&url, Some(&token_for(&root, "dev").await)).await;
    let change = |name: &str| {
        json!({"repository": repo, "branch": "main", "message": name,
               "files": [{"action": "write", "path": format!("{name}.txt"), "content": "x\n"}]})
    };
    let refused = dev.call("commit_files", change("dev")).await.unwrap_err();
    assert_eq!(code(&refused), "push_restricted", "{refused}");
    rel.call("commit_files", change("rel")).await.unwrap();
    let tag = dev
        .call("create_tag", json!({"repository": repo, "name": "v1"}))
        .await
        .unwrap_err();
    assert_eq!(code(&tag), "protected_tag", "{tag}");
    rel.call("create_tag", json!({"repository": repo, "name": "v1"}))
        .await
        .unwrap();
    for client in [root, rel, dev] {
        client.close().await;
    }
    server.shutdown().await;
}
