//! Authentication and scopes of the MCP endpoint (E03.4): token scopes decide which tools exist (listed
//! and callable), read-only and repository-restricted tokens, anonymous connections, the challenge with
//! the protected resource metadata, and sessions bound to their credentials.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use cove_core::instance::{self, UpdateInstanceSettings};
use cove_core::repos::{self, CreateRepository, Visibility};
use cove_core::tokens::{self, CreateToken};
use cove_core::{Actor, Ctx, RepoId, Scope, ScopeCategory, Scopes};
use cove_mcp::{Effect, ToolSpec};
use cove_test::TestServer;
use serde_json::{Value, json};
use support::raw::{self, Session};
use support::{connect, create_user, try_connect};

/// Creates a token of `user` named `name`; returns its value.
async fn token(
    ctx: &Ctx,
    user: &str,
    name: &str,
    scopes: &str,
    read_only: bool,
    repositories: Option<Vec<RepoId>>,
) -> String {
    let created = tokens::create_token(
        ctx,
        &Actor::System,
        CreateToken {
            user: Some(user.into()),
            name: name.to_owned(),
            scopes: Scopes::parse(scopes).expect("scopes"),
            read_only,
            repositories,
            ..CreateToken::default()
        },
    )
    .await
    .expect("create a token");
    created.secret.expose().to_owned()
}

/// Creates a repository of `owner`; returns its id.
async fn repository(ctx: &Ctx, owner: &str, name: &str, visibility: Visibility) -> RepoId {
    repos::create_repository(
        ctx,
        &Actor::System,
        CreateRepository {
            owner: Some(owner.into()),
            name: name.to_owned(),
            visibility,
            ..CreateRepository::default()
        },
    )
    .await
    .expect("create a repository")
    .id
}

/// The categories of a tool's scopes.
fn categories(spec: &ToolSpec) -> BTreeSet<ScopeCategory> {
    spec.scopes
        .iter()
        .filter_map(|scope| match scope {
            Scope::Category(_, category) => Some(*category),
            Scope::All => None,
        })
        .collect()
}

/// Scopes that lack every scope of the tool: write access to every other category, and, for a tool that
/// mutates, read access to its own categories (reading is not enough to change).
fn lacking(spec: &ToolSpec) -> String {
    let own = categories(spec);
    let mut others: Vec<ScopeCategory> = ScopeCategory::ALL
        .into_iter()
        .filter(|category| !own.contains(category))
        .collect();
    if spec.scopes.contains(&Scope::All) {
        // Write access to every category is `all`: leave one out.
        others.remove(0);
    }
    let mut scopes: Vec<String> = others
        .iter()
        .map(|category| format!("write:{}", category.as_str()))
        .collect();
    if spec.effect.mutates() {
        scopes.extend(own.iter().map(|category| format!("read:{}", category.as_str())));
    }
    scopes.join(",")
}

/// One scope of the tool as a token needs it: write access when the tool mutates.
fn enough(spec: &ToolSpec, scope: Scope) -> String {
    match scope {
        Scope::Category(_, category) if spec.effect.mutates() => {
            format!("write:{}", category.as_str())
        }
        other => other.to_string(),
    }
}

#[tokio::test]
async fn a_token_lacking_a_tools_scopes_neither_lists_nor_calls_it() {
    let server = TestServer::start().await;
    let ctx = server.services();
    // An administrator: what the user may do does not hide tools, so the scopes alone decide.
    create_user(ctx, "root", None, true).await;
    let url = server.url("/mcp?toolsets=all");
    let registry = cove_mcp::tools::registry();

    // The tools by what they need (their scopes and whether they mutate), so each case is one token.
    let mut groups: BTreeMap<(String, bool), Vec<&ToolSpec>> = BTreeMap::new();
    for tool in registry.tools() {
        let spec = tool.spec();
        let scopes: Vec<String> = spec.scopes.iter().map(ToString::to_string).collect();
        groups
            .entry((scopes.join(","), spec.effect.mutates()))
            .or_default()
            .push(spec);
    }
    let mut cases = 0;
    for (i, ((scopes, _), specs)) in groups.iter().enumerate() {
        let spec = specs[0];
        if scopes.is_empty() {
            // No scope needed: any token has them.
            let value = token(ctx, "root", &format!("any-{i}"), "read:misc", false, None).await;
            let names = connect(&url, Some(&value)).await.tool_names().await;
            for spec in specs {
                assert!(names.iter().any(|name| name == spec.name), "{}", spec.name);
            }
            continue;
        }
        let without = lacking(spec);
        let value = token(ctx, "root", &format!("lacking-{i}"), &without, false, None).await;
        let client = connect(&url, Some(&value)).await;
        let names = client.tool_names().await;
        for spec in specs {
            assert!(
                !names.iter().any(|name| name == spec.name),
                "{} is listed for a token with only {without}",
                spec.name
            );
            assert!(
                client.try_call_raw(spec.name, json!({})).await.is_err(),
                "{} can be called by a token with only {without}",
                spec.name
            );
            cases += 1;
        }
        client.close().await;
        // Each one of its scopes is enough.
        for (j, scope) in spec.scopes.iter().enumerate() {
            let with = enough(spec, *scope);
            let value = token(ctx, "root", &format!("enough-{i}-{j}"), &with, false, None).await;
            let names = connect(&url, Some(&value)).await.tool_names().await;
            for spec in specs {
                assert!(
                    names.iter().any(|name| name == spec.name),
                    "{} is missing for a token with {with}",
                    spec.name
                );
            }
        }
    }
    assert!(cases >= 10, "the registry has tools that need scopes");
    server.shutdown().await;
}

/// Lists the audit trail with `filter` until it holds a call (recording runs after the answer).
async fn trail_has(client: &support::Client, filter: Value) -> Value {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let page = client
            .call("list_tool_calls", filter.clone())
            .await
            .expect("list_tool_calls");
        if !page["items"].as_array().unwrap().is_empty() {
            return page;
        }
        assert!(Instant::now() < until, "the trail never had {filter}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_read_only_token_never_sees_a_tool_that_mutates() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let value = token(ctx, "root", "reader", "all", true, None).await;
    let client = connect(&server.url("/mcp?toolsets=all"), Some(&value)).await;

    let registry = cove_mcp::tools::registry();
    let reads: Vec<&str> = registry
        .tools()
        .iter()
        .filter(|tool| tool.spec().effect == Effect::Read)
        .map(|tool| tool.spec().name)
        .collect();
    assert_eq!(client.tool_names().await, reads);
    for tool in registry
        .tools()
        .iter()
        .filter(|tool| tool.spec().effect.mutates())
    {
        assert!(
            client.try_call_raw(tool.spec().name, json!({})).await.is_err(),
            "{}",
            tool.spec().name
        );
    }
    // Reading works; the refused command is in the audit trail as refused.
    let me = client.call("whoami", json!({})).await.unwrap();
    assert_eq!(me["token"]["read_only"], true);
    let refused = client
        .try_call_raw("create_repository", json!({ "name": "x" }))
        .await;
    assert!(refused.is_err());
    let page = trail_has(
        &client,
        json!({ "tool": "create_repository", "outcome": "refused" }),
    )
    .await;
    assert_eq!(page["items"][0]["actor"], "token");
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn a_token_restricted_to_repositories_sees_only_those() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    let mine = repository(ctx, "alice", "mine", Visibility::Private).await;
    repository(ctx, "alice", "other", Visibility::Public).await;
    repository(ctx, "bob", "open", Visibility::Public).await;
    repository(ctx, "bob", "closed", Visibility::Private).await;
    let url = server.url("/mcp?toolsets=repositories");

    // Without a restriction alice sees her repositories and the public ones.
    let free = token(ctx, "alice", "free", "write:repository", false, None).await;
    let client = connect(&url, Some(&free)).await;
    let page = client.call("list_repositories", json!({})).await.unwrap();
    let names: BTreeSet<&str> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|repo| repo["full_name"].as_str().unwrap())
        .collect();
    assert_eq!(names, BTreeSet::from(["alice/mine", "alice/other", "bob/open"]));
    client.close().await;

    let restricted = token(
        ctx,
        "alice",
        "restricted",
        "write:repository",
        false,
        Some(vec![mine]),
    )
    .await;
    let client = connect(&url, Some(&restricted)).await;
    let page = client.call("list_repositories", json!({})).await.unwrap();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{page}");
    assert_eq!(items[0]["full_name"], "alice/mine");
    let got = client
        .call(
            "get_repository",
            json!({ "repository": { "owner": "alice", "name": "mine" } }),
        )
        .await
        .unwrap();
    assert_eq!(got["id"], mine.get());

    // Every other repository is "not found", exactly like one that does not exist.
    let missing = client
        .call(
            "get_repository",
            json!({ "repository": { "owner": "alice", "name": "nothing" } }),
        )
        .await
        .unwrap_err();
    assert_eq!(missing["code"], "not_found");
    for (owner, name) in [("alice", "other"), ("bob", "open"), ("bob", "closed")] {
        let repository = json!({ "owner": owner, "name": name });
        let error = client
            .call("get_repository", json!({ "repository": repository }))
            .await
            .unwrap_err();
        assert_eq!(error, missing, "{owner}/{name}");
        let error = client
            .call(
                "update_repository",
                json!({ "repository": repository, "description": "changed" }),
            )
            .await
            .unwrap_err();
        assert_eq!(error, missing, "{owner}/{name}");
    }
    let updated = client
        .call(
            "update_repository",
            json!({ "repository": mine.get(), "description": "mine" }),
        )
        .await
        .unwrap();
    assert_eq!(updated["description"]["text"], "mine");
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn anonymous_connections_read_public_data_until_sign_in_is_required() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let url = server.url("/mcp?toolsets=all");

    let anonymous = connect(&url, None).await;
    let names = anonymous.tool_names().await;
    let registry = cove_mcp::tools::registry();
    for tool in registry.tools() {
        let spec = tool.spec();
        if spec.effect.mutates() {
            assert!(!names.iter().any(|name| name == spec.name), "{}", spec.name);
        }
    }
    for name in [
        "get_instance",
        "whoami",
        "list_toolsets",
        "list_users",
        "list_repositories",
    ] {
        assert!(names.iter().any(|listed| listed == name), "{name}");
    }
    // A tool that only needs the admin scope is not public data.
    assert!(!names.iter().any(|name| name == "list_tool_calls"));
    assert!(
        anonymous
            .try_call_raw("create_repository", json!({ "name": "x" }))
            .await
            .is_err()
    );
    let page = anonymous.call("list_repositories", json!({})).await.unwrap();
    assert!(page["items"].as_array().unwrap().is_empty());
    let instance = anonymous.call("get_instance", json!({})).await.unwrap();
    let base_url = instance["base_url"].as_str().unwrap().to_owned();

    instance::update_instance_settings(
        ctx,
        &Actor::System,
        UpdateInstanceSettings {
            require_sign_in: Some(true),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // The open anonymous session is refused from now on, and no new one opens.
    assert!(anonymous.try_call_raw("whoami", json!({})).await.is_err());
    let response = raw::post(&url, &[], &raw::initialize_body()).await;
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    assert_eq!(
        challenge,
        format!("Bearer resource_metadata=\"{base_url}/.well-known/oauth-protected-resource\"")
    );
    assert!(try_connect(&url, None).await.is_err());

    // A token still connects.
    let value = token(ctx, "root", "root", "read:repository", false, None).await;
    let client = connect(&url, Some(&value)).await;
    client.call("list_repositories", json!({})).await.unwrap();
    client.close().await;
    server.shutdown().await;
}

#[tokio::test]
async fn the_protected_resource_metadata_describes_the_endpoint() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "root", None, true).await;
    let value = token(ctx, "root", "root", "read:misc", false, None).await;
    let client = connect(&server.url("/mcp"), Some(&value)).await;
    let instance = client.call("get_instance", json!({})).await.unwrap();
    client.close().await;

    for path in [
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-protected-resource/mcp",
    ] {
        let response = reqwest::get(server.url(path)).await.unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/json")
        );
        let metadata: Value = response.json().await.unwrap();
        assert_eq!(metadata["resource"], instance["mcp_url"], "{metadata}");
        assert_eq!(metadata["bearer_methods_supported"], json!(["header"]));
        let scopes: Vec<&str> = metadata["scopes_supported"]
            .as_array()
            .unwrap()
            .iter()
            .map(|scope| scope.as_str().unwrap())
            .collect();
        assert_eq!(scopes.len(), 19, "all and read/write of nine categories");
        for scope in [
            "all",
            "read:repository",
            "write:repository",
            "read:admin",
            "write:user",
        ] {
            assert!(scopes.contains(&scope), "{scope}");
        }
        // The instance is its own authorization server (M18).
        assert_eq!(
            metadata["authorization_servers"],
            json!([server.base_url().trim_end_matches('/')])
        );
    }

    // A refused token gets the same pointer with its error.
    let response = raw::post(
        &server.url("/mcp"),
        &[(
            "authorization",
            "Bearer cove_0000000000000000000000000000000000000000",
        )],
        &raw::initialize_body(),
    )
    .await;
    assert_eq!(response.status(), 401);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    let base_url = instance["base_url"].as_str().unwrap();
    assert_eq!(
        challenge,
        format!(
            "Bearer error=\"invalid_token\", resource_metadata=\"{base_url}/.well-known/oauth-protected-resource\""
        )
    );
    server.shutdown().await;
}

#[tokio::test]
async fn a_session_belongs_to_the_credentials_that_opened_it() {
    let server = TestServer::start().await;
    let ctx = server.services();
    create_user(ctx, "alice", None, false).await;
    create_user(ctx, "bob", None, false).await;
    let alice = token(ctx, "alice", "alice", "read:repository", false, None).await;
    let bob = token(ctx, "bob", "bob", "read:repository", false, None).await;
    let other_of_alice = token(ctx, "alice", "second", "read:repository", false, None).await;
    let url = server.url("/mcp");
    let as_alice = format!("Bearer {alice}");
    let as_bob = format!("Bearer {bob}");
    let as_alice_again = format!("Bearer {other_of_alice}");

    let session = Session::open(&url, &[("authorization", as_alice.as_str())]).await;
    let list = raw::request(2, "tools/list");
    for (who, headers) in [
        ("another user's token", vec![("authorization", as_bob.as_str())]),
        (
            "another token of the same user",
            vec![("authorization", as_alice_again.as_str())],
        ),
        ("no token", vec![]),
    ] {
        let response = session.post(&headers, &list).await;
        assert_eq!(response.status(), 404, "{who}");
    }
    let names = session.tool_names(&[("authorization", as_alice.as_str())]).await;
    assert!(names.iter().any(|name| name == "whoami"), "{names:?}");

    // An anonymous session does not take a token either.
    let anonymous = Session::open(&url, &[]).await;
    let response = anonymous
        .post(&[("authorization", as_alice.as_str())], &list)
        .await;
    assert_eq!(response.status(), 404);
    assert!(!anonymous.tool_names(&[]).await.is_empty());
    server.shutdown().await;
}
