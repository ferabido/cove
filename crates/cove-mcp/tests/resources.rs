//! Repository content as MCP resources (E03.11): the resource template, files and directories read at a
//! revision with the permission checks of the services, the accessible repositories as roots, and the
//! resource link of `get_repository`.

mod support;

use cove_test::{GitClient, TestServer};
use rmcp::model::{ContentBlock, ReadResourceRequestParams, ResourceContents};
use serde_json::{Value, json};
use support::{connect, create_token, create_user};

/// A server with `alice`'s public repository `site` (README, `src/lib.rs`, a branch `feature/x` with a
/// file) and her private repository `secret`, pushed with the git client of the harness.
async fn start() -> Option<(TestServer, String)> {
    let git = GitClient::find()?;
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let token = create_token(server.services(), "alice", "all").await;
    let alice = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    for (name, visibility) in [("site", "public"), ("secret", "private")] {
        alice
            .call(
                "create_repository",
                json!({"name": name, "visibility": visibility}),
            )
            .await
            .unwrap();
        let work = git.env().work_dir();
        git.run(&work, ["init", "-q", "-b", "main", name]);
        let local = work.join(name);
        std::fs::create_dir_all(local.join("src")).unwrap();
        std::fs::write(
            local.join("README.md"),
            format!("# {name}\nline two\nline three\n"),
        )
        .unwrap();
        std::fs::write(local.join("src/lib.rs"), "pub fn site() {}\n").unwrap();
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "first"]);
        git.run(&local, ["switch", "-q", "-c", "feature/x"]);
        std::fs::write(local.join("x.txt"), "on the branch\n").unwrap();
        git.run(&local, ["add", "-A"]);
        git.run(&local, ["commit", "-q", "-m", "x"]);
        git.run(&local, ["switch", "-q", "main"]);
        let url = server.url(&format!("/alice/{name}.git")).replacen(
            "http://",
            &format!("http://x-access-token:{token}@"),
            1,
        );
        git.run(&local, ["push", "-q", &url, "main", "feature/x"]);
    }
    alice.close().await;
    Some((server, token))
}

fn text_of(contents: &ResourceContents) -> &str {
    match contents {
        ResourceContents::TextResourceContents { text, .. } => text,
        other => panic!("not text: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_and_directories_are_resources_with_permission_checks() {
    let Some((server, token)) = start().await else {
        return;
    };
    let alice = connect(&server.url("/mcp?toolsets=all"), Some(&token)).await;
    let peer = &alice.service;

    let templates = peer.list_resource_templates(None).await.unwrap();
    // The repository content and the event feed (E03.13).
    assert_eq!(templates.resource_templates.len(), 2);
    assert_eq!(
        templates.resource_templates[0].uri_template,
        "cove-feed://{owner}/{repo}{/kind,number}{?cursor}"
    );
    assert_eq!(
        templates.resource_templates[1].uri_template,
        "cove://{owner}/{repo}/{ref}/{+path}{?lines,cursor}"
    );

    // Roots: both repositories for alice.
    let roots = peer.list_all_resources().await.unwrap();
    let names: Vec<_> = roots.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["alice/secret", "alice/site"]);
    assert_eq!(roots[1].uri, "cove://alice/site/HEAD/");

    // A file, a line range, a revision with a slash.
    let read = |uri: &str| ReadResourceRequestParams::new(uri);
    let file = peer
        .read_resource(read("cove://alice/site/HEAD/README.md"))
        .await
        .unwrap();
    assert_eq!(text_of(&file.contents[0]), "# site\nline two\nline three\n");
    let lines = peer
        .read_resource(read("cove://alice/site/main/README.md?lines=2-2"))
        .await
        .unwrap();
    assert_eq!(text_of(&lines.contents[0]), "line two\n");
    let branch = peer
        .read_resource(read("cove://alice/site/feature%2Fx/x.txt"))
        .await
        .unwrap();
    assert_eq!(text_of(&branch.contents[0]), "on the branch\n");

    // A directory: a JSON listing, and the same children as resources through directory/read.
    let dir = peer.read_resource(read("cove://alice/site/HEAD/")).await.unwrap();
    let listing: Value = serde_json::from_str(text_of(&dir.contents[0])).unwrap();
    let names: Vec<_> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["src", "README.md"]);
    assert_eq!(listing["entries"][0]["uri"], "cove://alice/site/HEAD/src");
    let children = peer
        .read_resource(read("cove://alice/site/HEAD/src"))
        .await
        .unwrap();
    let children: Value = serde_json::from_str(text_of(&children.contents[0])).unwrap();
    assert_eq!(children["entries"][0]["uri"], "cove://alice/site/HEAD/src/lib.rs");
    assert_eq!(children["next_uri"], Value::Null);

    // Unknown things are resource-not-found; a bad URI is invalid params.
    let missing = peer
        .read_resource(read("cove://alice/site/HEAD/none.txt"))
        .await
        .unwrap_err();
    assert!(
        missing.to_string().contains("-32002") || missing.to_string().contains("not exist"),
        "{missing}"
    );
    let bad = peer.read_resource(read("http://alice/site")).await.unwrap_err();
    assert!(bad.to_string().contains("invalid"), "{bad}");

    // The tool result links to the repository root.
    let result = alice
        .call_raw(
            "get_repository",
            json!({"repository": {"owner": "alice", "name": "site"}}),
        )
        .await;
    let link = result
        .content
        .iter()
        .find_map(ContentBlock::as_resource_link)
        .expect("a resource link");
    assert_eq!(link.uri, "cove://alice/site/main/");
    alice.close().await;

    // Bob sees the public repository only; the private one is not found.
    let bob_token = create_token(server.services(), "bob", "all").await;
    let bob = connect(&server.url("/mcp"), Some(&bob_token)).await;
    let roots = bob.service.list_all_resources().await.unwrap();
    assert_eq!(
        roots.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["alice/site"]
    );
    bob.service
        .read_resource(read("cove://alice/site/HEAD/README.md"))
        .await
        .unwrap();
    let hidden = bob
        .service
        .read_resource(read("cove://alice/secret/HEAD/README.md"))
        .await
        .unwrap_err();
    let nothing = bob
        .service
        .read_resource(read("cove://alice/nothing/HEAD/README.md"))
        .await
        .unwrap_err();
    assert_eq!(
        hidden.to_string(),
        nothing.to_string(),
        "private and missing look the same"
    );
    bob.close().await;

    // Without credentials: public content only (the instance does not require sign-in).
    let anonymous = connect(&server.url("/mcp"), None).await;
    anonymous
        .service
        .read_resource(read("cove://alice/site/HEAD/src/lib.rs"))
        .await
        .unwrap();
    anonymous
        .service
        .read_resource(read("cove://alice/secret/HEAD/README.md"))
        .await
        .unwrap_err();
    anonymous.close().await;
    server.shutdown().await;
}
