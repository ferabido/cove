//! Toolsets and dynamic discovery (E03.5): the small default list and its token budget, choosing
//! toolsets by query parameter or header, `list_toolsets`, `enable_toolset` and `disable_toolset` with
//! `notifications/tools/list_changed`.

mod support;

use cove_mcp::tools::{DEFAULT_TOOL_LIST_TOKENS, estimated_tokens};
use cove_test::TestServer;
use serde_json::{Value, json};
use support::raw::{self, Session};
use support::{connect, create_token, create_user};

/// Sets the toolsets new sessions start with (the instance setting, E03.21).
async fn set_defaults(ctx: &cove_core::Ctx, names: &[&str]) {
    cove_core::instance::update_instance_settings(
        ctx,
        &cove_core::Actor::System,
        cove_core::instance::UpdateInstanceSettings {
            mcp_default_toolsets: Some(names.iter().map(|name| (*name).to_owned()).collect()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

/// The names of the tools of `toolsets`, in registry order.
fn tools_of(toolsets: &[&str]) -> Vec<String> {
    let registry = cove_mcp::tools::registry();
    registry
        .tools()
        .iter()
        .filter(|tool| toolsets.contains(&tool.spec().toolset))
        .map(|tool| tool.spec().name.to_owned())
        .collect()
}

#[tokio::test]
async fn the_default_tool_list_stays_within_its_budget() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    // The longest default list: an administrator's token with every scope.
    let token = create_token(ctx, "root", "all").await;
    let client = connect(&server.url("/mcp"), Some(&token)).await;

    let registry = cove_mcp::tools::registry();
    let configured = cove_core::instance::mcp_default_toolsets(ctx);
    let defaults: Vec<&str> = registry.default_toolsets(&configured).into_iter().collect();
    assert_eq!(defaults, ["code", "instance", "pulls", "repositories"]);
    let tools = client.list_tools().await;
    let names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
    assert_eq!(names, tools_of(&defaults));

    let bytes = serde_json::to_vec(&json!({ "tools": tools })).unwrap().len();
    let tokens = estimated_tokens(bytes);
    assert!(
        tokens <= DEFAULT_TOOL_LIST_TOKENS,
        "the default tool list is {bytes} bytes, about {tokens} tokens, over its budget of \
         {DEFAULT_TOOL_LIST_TOKENS}: move tools to a toolset that is not on by default"
    );
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn a_connection_chooses_its_toolsets_in_the_url_or_a_header() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let token = create_token(ctx, "root", "all").await;

    for (query, toolsets) in [
        ("users", &["instance", "users"][..]),
        (
            "default, users",
            &["instance", "repositories", "code", "pulls", "users"][..],
        ),
        ("repositories,users", &["instance", "users", "repositories"][..]),
        (
            "all",
            &[
                "instance",
                "users",
                "repositories",
                "code",
                "stars",
                "releases",
                "attachments",
                "packages",
                "access",
                "search",
                "organizations",
                "issues",
                "projects",
                "notifications",
                "applications",
                "admin",
                "code_write",
                "pulls",
                "reviews",
                "hooks",
                "protection",
                "mirrors",
                "wiki",
                "social",
                "pulls_advanced",
                "lfs",
                "actions",
                "surface",
            ][..],
        ),
        ("", &["instance", "repositories", "code", "pulls"][..]),
    ] {
        let url = server.url(&format!("/mcp?toolsets={query}"));
        let client = connect(&url, Some(&token)).await;
        assert_eq!(client.tool_names().await, tools_of(toolsets), "{query}");
        client.close().await;
    }

    // The header works like the query parameter; both together add up.
    let auth = format!("Bearer {token}");
    let url = server.url("/mcp");
    let session = Session::open(
        &url,
        &[
            ("authorization", auth.as_str()),
            ("x-mcp-toolsets", "repositories"),
        ],
    )
    .await;
    let names = session.tool_names(&[("authorization", auth.as_str())]).await;
    assert_eq!(names, tools_of(&["instance", "repositories"]));
    let url = server.url("/mcp?toolsets=users");
    let session = Session::open(
        &url,
        &[("authorization", auth.as_str()), ("x-mcp-toolsets", "admin")],
    )
    .await;
    let names = session.tool_names(&[("authorization", auth.as_str())]).await;
    assert_eq!(names, tools_of(&["instance", "users", "admin"]));
    server.shutdown().await;
}

#[tokio::test]
async fn unknown_toolsets_are_refused_with_the_known_ones() {
    let server = TestServer::start().await;
    for (path, headers) in [
        ("/mcp?toolsets=users,nope", &[][..]),
        ("/mcp", &[("x-mcp-toolsets", "nope")][..]),
    ] {
        let response = raw::post(&server.url(path), headers, &raw::initialize_body()).await;
        assert_eq!(response.status(), 400, "{path} {headers:?}");
        let text = response.text().await.unwrap();
        assert!(text.contains("unknown toolset `nope`"), "{text}");
        assert!(text.contains("repositories") && text.contains("`all`"), "{text}");
    }
    let response = raw::post(
        &server.url("/mcp?toolsets=%3Cscript%3E"),
        &[],
        &raw::initialize_body(),
    )
    .await;
    assert_eq!(response.status(), 400);
    let text = response.text().await.unwrap();
    assert!(
        !text.contains("<script>"),
        "malformed names are not echoed: {text}"
    );
    server.shutdown().await;
}

/// The entry of `name` in a `list_toolsets` result.
fn entry<'a>(list: &'a Value, name: &str) -> &'a Value {
    list["toolsets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|toolset| toolset["name"] == name)
        .unwrap_or_else(|| panic!("{name} in {list}"))
}

#[tokio::test]
async fn enabling_a_toolset_changes_the_tool_list_and_notifies_the_client() {
    let server = TestServer::start().await;
    let ctx = server.services();
    set_defaults(ctx, &["instance"]).await;
    create_user(ctx, "root", None, true).await;
    let token = create_token(ctx, "root", "all").await;
    let client = connect(&server.url("/mcp"), Some(&token)).await;
    assert_eq!(client.tool_names().await, tools_of(&["instance"]));

    let list = client.call("list_toolsets", json!({})).await.unwrap();
    let registry = cove_mcp::tools::registry();
    assert_eq!(
        list["toolsets"].as_array().unwrap().len(),
        registry.toolsets().len()
    );
    for toolset in registry.toolsets() {
        let listed = entry(&list, toolset.name);
        assert_eq!(listed["enabled"], toolset.name == "instance", "{listed}");
        assert_eq!(listed["tool_count"], tools_of(&[toolset.name]).len(), "{listed}");
        assert_eq!(listed["description"], toolset.description);
    }

    let enabled = client
        .call("enable_toolset", json!({ "name": "repositories" }))
        .await
        .unwrap();
    assert_eq!(enabled["changed"], true);
    assert_eq!(enabled["enabled"], true);
    assert_eq!(enabled["tools"], json!(tools_of(&["repositories"])));
    client.wait_tool_list_changed(1).await;
    assert_eq!(client.tool_names().await, tools_of(&["instance", "repositories"]));
    client.call("list_repositories", json!({})).await.unwrap();

    // Enabling it again changes nothing.
    let again = client
        .call("enable_toolset", json!({ "name": "repositories" }))
        .await
        .unwrap();
    assert_eq!(again["changed"], false);
    // The harness's helper calls the same tool.
    let users = client.enable_toolset("users").await.unwrap();
    assert_eq!(users["changed"], true);
    client.wait_tool_list_changed(2).await;
    assert_eq!(entry(&client.toolsets().await.unwrap(), "users")["enabled"], true);

    let disabled = client
        .call("disable_toolset", json!({ "name": "repositories" }))
        .await
        .unwrap();
    assert_eq!(
        (disabled["changed"].clone(), disabled["enabled"].clone()),
        (json!(true), json!(false))
    );
    client.wait_tool_list_changed(3).await;
    assert_eq!(client.tool_names().await, tools_of(&["instance", "users"]));
    assert!(
        client.try_call_raw("list_repositories", json!({})).await.is_err(),
        "a tool of a disabled toolset cannot be called"
    );
    assert_eq!(client.tool_list_changed(), 3, "only changes are announced");

    // Errors say what to do.
    let reserved = client
        .call("disable_toolset", json!({ "name": "instance" }))
        .await
        .unwrap_err();
    assert_eq!(reserved["code"], "invalid");
    assert_eq!(
        reserved["fields"],
        json!([{ "field": "name", "code": "reserved" }])
    );
    let unknown = client
        .call("enable_toolset", json!({ "name": "nope" }))
        .await
        .unwrap_err();
    assert_eq!(unknown["code"], "invalid");
    assert_eq!(unknown["fields"], json!([{ "field": "name", "code": "unknown" }]));
    let message = unknown["message"].as_str().unwrap();
    assert!(
        message.contains("repositories") && message.contains("list_toolsets"),
        "{message}"
    );
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn the_discovery_tools_count_only_what_the_token_may_use() {
    let server = TestServer::start().await;
    let ctx = server.services();
    set_defaults(ctx, &["instance"]).await;
    create_user(ctx, "alice", None, false).await;
    // A token that may read repositories only.
    let token = create_token(ctx, "alice", "read:repository").await;
    let client = connect(&server.url("/mcp"), Some(&token)).await;

    let list = client.call("list_toolsets", json!({})).await.unwrap();
    assert_eq!(
        entry(&list, "instance")["tool_count"],
        tools_of(&["instance"]).len()
    );
    assert_eq!(
        entry(&list, "repositories")["tool_count"],
        3,
        "list, get and list_forks only"
    );
    assert_eq!(entry(&list, "users")["tool_count"], 0);
    assert_eq!(entry(&list, "admin")["tool_count"], 0);

    let enabled = client
        .call("enable_toolset", json!({ "name": "repositories" }))
        .await
        .unwrap();
    assert_eq!(
        enabled["tools"],
        json!(["list_repositories", "get_repository", "list_forks"])
    );
    client.wait_tool_list_changed(1).await;
    let mut expected = tools_of(&["instance"]);
    expected.extend([
        "list_repositories".to_owned(),
        "get_repository".to_owned(),
        "list_forks".to_owned(),
    ]);
    assert_eq!(client.tool_names().await, expected);
    let users = client.enable_toolset("users").await.unwrap();
    assert_eq!(users["tools"], json!([]), "no users tool for this token");
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn a_changed_setting_changes_the_tool_list_of_new_sessions() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let token = create_token(ctx, "root", "all").await;

    // The built-in default: instance, repositories, code and pulls.
    let first = connect(&server.url("/mcp"), Some(&token)).await;
    assert_eq!(
        first.tool_names().await,
        tools_of(&["instance", "repositories", "code", "pulls"])
    );

    // An administrator changes it; the open session keeps its list, a new one starts with the new.
    set_defaults(ctx, &["users", "issues"]).await;
    assert_eq!(
        first.tool_names().await,
        tools_of(&["instance", "repositories", "code", "pulls"])
    );
    let second = connect(&server.url("/mcp"), Some(&token)).await;
    assert_eq!(
        second.tool_names().await,
        tools_of(&["instance", "users", "issues"])
    );
    // `default` in a connection's own choice means the setting too; the choice still wins.
    let chosen = connect(&server.url("/mcp?toolsets=default,stars"), Some(&token)).await;
    assert_eq!(
        chosen.tool_names().await,
        tools_of(&["instance", "users", "issues", "stars"])
    );
    let own = connect(&server.url("/mcp?toolsets=stars"), Some(&token)).await;
    assert_eq!(own.tool_names().await, tools_of(&["instance", "stars"]));

    // An empty list leaves the discovery toolset only.
    set_defaults(ctx, &[]).await;
    let bare = connect(&server.url("/mcp"), Some(&token)).await;
    assert_eq!(bare.tool_names().await, tools_of(&["instance"]));
    for client in [first, second, chosen, own, bare] {
        client.close().await;
    }
    server.shutdown().await;
}

#[test]
fn the_toolset_names_of_the_setting_are_the_registry_s() {
    let registry = cove_mcp::tools::registry();
    let names: Vec<&str> = registry.toolsets().iter().map(|toolset| toolset.name).collect();
    assert_eq!(names, cove_core::instance::MCP_TOOLSETS);
    for name in cove_core::instance::MCP_DEFAULT_TOOLSETS {
        assert!(names.contains(name), "{name}");
    }
}
