//! The `protection` toolset (E11.20) through an MCP client: rules for branches and tags, the push and merge
//! checks they cause and the explanations of refusals.

mod support;

use cove_test::TestServer;
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

struct World {
    server: TestServer,
    owner: support::Client,
    bob: support::Client,
    repo: Value,
}

async fn world() -> World {
    let server = TestServer::start().await;
    let ctx = server.services();
    for name in ["owner", "bob"] {
        create_user(ctx, name, None, false).await;
    }
    let url = server.url("/mcp?toolsets=all");
    let owner = connect(&url, Some(&create_token(ctx, "owner", "all").await)).await;
    let bob = connect(&url, Some(&create_token(ctx, "bob", "all").await)).await;
    let created = owner
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "private"}),
        )
        .await
        .unwrap();
    let repo = json!(created["id"].as_i64().unwrap());
    owner
        .call(
            "add_collaborator",
            json!({"repository": repo, "user": "bob", "role": "write"}),
        )
        .await
        .unwrap();
    owner
        .call(
            "commit_files",
            json!({"repository": repo, "branch": "main", "message": "Start",
                   "files": [{"action": "write", "path": "README.md", "content": "# app\n"}]}),
        )
        .await
        .unwrap();
    World {
        server,
        owner,
        bob,
        repo,
    }
}

#[tokio::test]
async fn rule_tools_create_list_update_and_delete_with_confirmation() {
    let w = world().await;
    let rule = w
        .owner
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "branch", "pattern": "main", "require_pull_request": true,
                   "required_approvals": 1, "required_contexts": ["ci/*"], "push_allow": {"users": ["bob"]}}),
        )
        .await
        .unwrap();
    assert_eq!(rule["kind"], "branch");
    assert_eq!(rule["pattern"]["untrusted"], true);
    assert_eq!(rule["pattern"]["text"], "main");
    assert_eq!(rule["required_approvals"], 1);
    assert_eq!(rule["block_on_changes_requested"], true, "on by default");
    assert_eq!(rule["push_allow"]["users"][0]["name"]["text"], "bob");
    let id = rule["id"].as_i64().unwrap();

    // Only administrators of the repository manage and read rules.
    for tool in ["list_protection_rules"] {
        assert!(w.bob.call(tool, json!({"repository": w.repo})).await.is_err());
    }
    let denied = w
        .bob
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "branch", "pattern": "dev"}),
        )
        .await
        .unwrap_err();
    assert_eq!(denied["code"], "forbidden", "{denied}");

    // Validation and uniqueness.
    let twice = w
        .owner
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "branch", "pattern": "main"}),
        )
        .await
        .unwrap_err();
    assert_eq!(twice["conflict"], "rule_exists", "{twice}");
    let bad_tag = w
        .owner
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "tag", "pattern": "v*", "required_approvals": 1}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad_tag["code"], "invalid", "{bad_tag}");
    w.owner
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "tag", "pattern": "v*"}),
        )
        .await
        .unwrap();

    let all = w
        .owner
        .call("list_protection_rules", json!({"repository": w.repo}))
        .await
        .unwrap();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    let tags = w
        .owner
        .call(
            "list_protection_rules",
            json!({"repository": w.repo, "kind": "tag"}),
        )
        .await
        .unwrap();
    assert_eq!(tags["items"].as_array().unwrap().len(), 1);
    let paged = w
        .owner
        .call("list_protection_rules", json!({"repository": w.repo, "limit": 1}))
        .await
        .unwrap();
    assert!(paged["next_cursor"].is_string());

    let updated = w
        .owner
        .call(
            "update_protection_rule",
            json!({"repository": w.repo, "rule": id, "required_approvals": 2, "push_allow": {"roles": ["admin"]}}),
        )
        .await
        .unwrap();
    assert_eq!(updated["required_approvals"], 2);
    assert_eq!(updated["require_pull_request"], true, "what is not given stays");
    assert_eq!(updated["push_allow"]["roles"], json!(["admin"]));
    assert_eq!(updated["push_allow"]["users"], json!([]));

    // Deleting asks for the pattern.
    let unconfirmed = w
        .owner
        .call(
            "delete_protection_rule",
            json!({"repository": w.repo, "rule": id, "confirm": "dev"}),
        )
        .await
        .unwrap_err();
    assert_eq!(unconfirmed["code"], "invalid", "{unconfirmed}");
    w.owner
        .call(
            "delete_protection_rule",
            json!({"repository": w.repo, "rule": id, "confirm": "main"}),
        )
        .await
        .unwrap();
    let gone = w
        .owner
        .call(
            "update_protection_rule",
            json!({"repository": w.repo, "rule": id}),
        )
        .await
        .unwrap_err();
    assert_eq!(gone["code"], "not_found");
    w.server.shutdown().await;
}

#[tokio::test]
async fn protected_branches_and_tags_refuse_the_code_tools_and_explain_why() {
    let w = world().await;
    w.owner
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "branch", "pattern": "main", "require_pull_request": true}),
        )
        .await
        .unwrap();
    w.owner
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "tag", "pattern": "v*"}),
        )
        .await
        .unwrap();
    let commit = json!({"repository": w.repo, "branch": "main", "message": "Direct",
                        "files": [{"action": "write", "path": "x.txt", "content": "x\n"}]});
    let refused = w.bob.call("commit_files", commit.clone()).await.unwrap_err();
    assert_eq!(refused["conflict"], "pull_request_required", "{refused}");
    let tag = w
        .bob
        .call("create_tag", json!({"repository": w.repo, "name": "v1"}))
        .await
        .unwrap_err();
    assert_eq!(tag["conflict"], "protected_tag", "{tag}");
    let delete = w
        .bob
        .call(
            "delete_branch",
            json!({"repository": w.repo, "name": "main", "confirm": "owner/app:main"}),
        )
        .await
        .unwrap_err();
    assert!(
        delete["conflict"] == "default_branch" || delete["conflict"] == "deletion_blocked",
        "{delete}"
    );

    // The explanation says the same, without doing it.
    let explained = w
        .bob
        .call(
            "explain_protection",
            json!({"repository": w.repo, "reference": "refs/heads/main", "action": "update"}),
        )
        .await
        .unwrap();
    assert_eq!(explained["operation"], "push");
    assert_eq!(explained["allowed"], false);
    assert_eq!(explained["protected"], true);
    assert_eq!(explained["refusal"], "pull_request_required");
    let force = w
        .bob
        .call(
            "explain_protection",
            json!({"repository": w.repo, "reference": "refs/heads/main", "action": "force_update"}),
        )
        .await
        .unwrap();
    assert_eq!(force["refusal"], "force_push_blocked");
    let free = w
        .bob
        .call(
            "explain_protection",
            json!({"repository": w.repo, "reference": "refs/heads/topic", "action": "create"}),
        )
        .await
        .unwrap();
    assert_eq!(
        (free["allowed"].as_bool(), free["protected"].as_bool()),
        (Some(true), Some(false))
    );
    // The owner is an administrator, exempt.
    let owner = w
        .owner
        .call(
            "explain_protection",
            json!({"repository": w.repo, "reference": "refs/tags/v1", "action": "create"}),
        )
        .await
        .unwrap();
    assert_eq!(owner["allowed"], true);
    assert!(
        w.bob
            .call("explain_protection", json!({"repository": w.repo}))
            .await
            .is_err(),
        "a reference or a pull request is needed"
    );
    w.server.shutdown().await;
}

#[tokio::test]
async fn a_merge_is_explained_and_refused_until_the_rule_is_met_and_an_administrator_may_override() {
    let w = world().await;
    w.owner
        .call(
            "commit_files",
            json!({"repository": w.repo, "branch": "feature", "create_branch": true, "start": "main",
                   "message": "Feature", "files": [{"action": "write", "path": "f.txt", "content": "f\n"}]}),
        )
        .await
        .unwrap();
    w.bob
        .call(
            "create_pull_request",
            json!({"repository": w.repo, "head": "feature", "title": "Feature"}),
        )
        .await
        .unwrap();
    w.owner
        .call(
            "create_protection_rule",
            json!({"repository": w.repo, "kind": "branch", "pattern": "main", "required_approvals": 1,
                   "required_contexts": ["ci/*"]}),
        )
        .await
        .unwrap();

    let detail = w
        .bob
        .call("get_pull_request", json!({"repository": w.repo, "number": 1}))
        .await
        .unwrap();
    let codes: Vec<_> = detail["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["approvals_required", "status_missing"], "{detail}");

    let explained = w
        .bob
        .call("explain_protection", json!({"repository": w.repo, "pull": 1}))
        .await
        .unwrap();
    assert_eq!(explained["operation"], "merge");
    assert_eq!(explained["allowed"], false);
    assert_eq!(explained["may_override"], false);
    assert_eq!(explained["blockers"][0]["have"], 0);
    assert_eq!(explained["blockers"][0]["need"], 1);
    let admin = w
        .owner
        .call("explain_protection", json!({"repository": w.repo, "pull": 1}))
        .await
        .unwrap();
    assert_eq!(admin["may_override"], true);

    let refused = w
        .bob
        .call(
            "merge_pull_request",
            json!({"repository": w.repo, "number": 1, "confirm": "owner/app#1"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused["conflict"], "approvals_required", "{refused}");
    // A writer cannot override.
    let override_denied = w
        .bob
        .call(
            "merge_pull_request",
            json!({"repository": w.repo, "number": 1, "confirm": "owner/app#1", "override_protection": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(
        override_denied["conflict"], "override_not_allowed",
        "{override_denied}"
    );
    // An administrator may, and it is recorded.
    let merged = w
        .owner
        .call(
            "merge_pull_request",
            json!({"repository": w.repo, "number": 1, "confirm": "owner/app#1", "override_protection": true}),
        )
        .await
        .unwrap();
    assert_eq!(merged["status"], "merged", "{merged}");
    let after = w
        .owner
        .call(
            "get_pull_request",
            json!({"repository": w.repo, "number": 1, "timeline_limit": 10}),
        )
        .await
        .unwrap();
    assert!(
        after.to_string().contains("pull_merge_overridden") || after["state"] == "merged",
        "{after}"
    );
    w.server.shutdown().await;
}
