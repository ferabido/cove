//! The wiki tools (E17.1, E17.3) through an MCP client, and the wiki as a git repository over HTTP.

mod support;

use cove_test::{GitClient, TestServer};
use serde_json::json;
use support::{Client, connect, create_token, create_user};

async fn client_of(server: &TestServer, user: &str) -> Client {
    let token = create_token(server.services(), user, "all").await;
    connect(&server.url("/mcp?toolsets=all"), Some(&token)).await
}

async fn start() -> (TestServer, Client, Client, serde_json::Value) {
    let server = TestServer::start().await;
    for name in ["owner", "bob"] {
        create_user(server.services(), name, None, false).await;
    }
    let owner = client_of(&server, "owner").await;
    let bob = client_of(&server, "bob").await;
    let repo = owner
        .call(
            "create_repository",
            json!({"name": "app", "visibility": "public"}),
        )
        .await
        .unwrap()["id"]
        .clone();
    (server, owner, bob, repo)
}

#[tokio::test]
async fn pages_are_written_read_renamed_and_deleted_through_the_tools() {
    let (_server, owner, bob, repo) = start().await;
    let empty = owner
        .call("list_wiki_pages", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(empty["items"].as_array().unwrap().len(), 0);
    assert_eq!(
        owner
            .call("get_wiki_page", json!({"repository": repo, "name": "Home"}))
            .await
            .unwrap_err()["code"],
        "not_found"
    );

    let made = owner
        .call(
            "write_wiki_page",
            json!({"repository": repo, "name": "Home", "content": "# Home\nSee [[Install notes]].\n"}),
        )
        .await
        .unwrap();
    assert_eq!(made["page"]["name"], "Home");
    assert_eq!(made["page"]["content"]["untrusted"], true);
    assert!(made["commit"].is_string());
    let sha = made["page"]["sha"].as_str().unwrap().to_owned();
    owner
        .call(
            "write_wiki_page",
            json!({"repository": repo, "name": "guide/Install notes", "content": "steps\n", "create_only": true}),
        )
        .await
        .unwrap();

    // Everybody reads a public wiki.
    let listed = bob
        .call("list_wiki_pages", json!({"repository": repo}))
        .await
        .unwrap();
    let names: Vec<_> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["guide/Install-notes", "Home"]);
    let page = bob
        .call(
            "get_wiki_page",
            json!({"repository": repo, "name": "guide/Install notes"}),
        )
        .await
        .unwrap();
    assert_eq!(page["content"]["text"], "steps\n");
    assert_eq!(page["title"]["text"], "Install notes");
    assert!(
        page["path"]
            .as_str()
            .unwrap()
            .ends_with("/owner/app/wiki/guide/Install-notes")
    );

    // Writes need write access.
    assert_eq!(
        bob.call(
            "write_wiki_page",
            json!({"repository": repo, "name": "Home", "content": "x"})
        )
        .await
        .unwrap_err()["code"],
        "forbidden"
    );

    // Concurrency.
    let stale = owner
        .call(
            "write_wiki_page",
            json!({"repository": repo, "name": "Home", "content": "two\n", "expected_sha": sha}),
        )
        .await
        .unwrap();
    assert_ne!(stale["page"]["sha"], json!(sha));
    let conflict = owner
        .call(
            "write_wiki_page",
            json!({"repository": repo, "name": "Home", "content": "three\n", "expected_sha": sha}),
        )
        .await
        .unwrap_err();
    assert_eq!(conflict["code"], "conflict");
    assert_eq!(conflict["conflict"], "page_changed");
    let exists = owner
        .call(
            "write_wiki_page",
            json!({"repository": repo, "name": "Home", "content": "x", "create_only": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(exists["conflict"], "page_exists");

    // Rename and delete (with confirmation).
    let renamed = owner
        .call(
            "rename_wiki_page",
            json!({"repository": repo, "name": "guide/Install notes", "new_name": "Setup"}),
        )
        .await
        .unwrap();
    assert_eq!(renamed["page"]["name"], "Setup");
    let wrong = owner
        .call(
            "delete_wiki_page",
            json!({"repository": repo, "name": "Setup", "confirm": "owner/app:Other"}),
        )
        .await
        .unwrap_err();
    assert_eq!(wrong["code"], "invalid");
    owner
        .call(
            "delete_wiki_page",
            json!({"repository": repo, "name": "Setup", "confirm": "owner/app:Setup"}),
        )
        .await
        .unwrap();
    assert_eq!(
        owner
            .call("get_wiki_page", json!({"repository": repo, "name": "Setup"}))
            .await
            .unwrap_err()["code"],
        "not_found"
    );
    let left = owner
        .call("list_wiki_pages", json!({"repository": repo}))
        .await
        .unwrap();
    assert_eq!(left["items"].as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_wiki_is_a_git_repository_with_the_permissions_of_the_wiki_unit() {
    let Some(git) = GitClient::find() else { return };
    let (server, owner, bob, repo) = start().await;
    owner
        .call(
            "write_wiki_page",
            json!({"repository": repo, "name": "Home", "content": "# Home\n"}),
        )
        .await
        .unwrap();
    let owner_token = create_token(server.services(), "owner", "write:repository").await;
    let bob_token = create_token(server.services(), "bob", "write:repository").await;
    let url = |token: &str| {
        server
            .url("/owner/app.wiki.git")
            .replacen("http://", &format!("http://x-access-token:{token}@"), 1)
    };

    // Clone: the page is a Markdown file in the root; the code repository is not mixed in.
    let work = git.env().work_dir();
    git.run(&work, ["clone", "-q", &url(&owner_token), "wiki"]);
    let clone = work.join("wiki");
    assert_eq!(
        std::fs::read_to_string(clone.join("Home.md")).unwrap(),
        "# Home\n"
    );
    let log = git.run(&clone, ["log", "--format=%an|%s"]);
    assert_eq!(log.trim(), "owner|Add page 'Home'");

    // Push a page and a folder from git: the tools see them at once.
    std::fs::create_dir_all(clone.join("docs")).unwrap();
    std::fs::write(clone.join("docs/Usage-guide.md"), "usage\n").unwrap();
    std::fs::write(clone.join("Home.md"), "# Home\nedited with git\n").unwrap();
    git.run(&clone, ["add", "-A"]);
    git.run(&clone, ["commit", "-q", "-m", "From git"]);
    git.run(&clone, ["push", "-q", "origin", "HEAD"]);
    let page = owner
        .call(
            "get_wiki_page",
            json!({"repository": repo, "name": "docs/Usage guide"}),
        )
        .await
        .unwrap();
    assert_eq!(page["content"]["text"], "usage\n");
    let home = owner
        .call("get_wiki_page", json!({"repository": repo, "name": "Home"}))
        .await
        .unwrap();
    assert_eq!(home["last_revision"]["summary"]["text"], "From git");

    // Anonymous clients clone a public wiki; strangers cannot push; neither touches the code repository.
    git.run(&work, ["clone", "-q", &server.url("/owner/app.wiki.git"), "anon"]);
    assert!(work.join("anon/Home.md").exists());
    let denied = git
        .command(&clone)
        .args(["push", &url(&bob_token), "HEAD:refs/heads/bob"])
        .output();
    assert!(!denied.success(), "{}", denied.stderr());
    let code = git
        .command(&work)
        .args(["ls-remote", &server.url("/owner/app.git")])
        .output();
    assert!(!code.stdout().contains("Home"), "{}", code.stdout());

    // A wiki that nobody wrote has nothing to clone.
    let other = bob
        .call(
            "create_repository",
            json!({"name": "blank", "visibility": "public"}),
        )
        .await
        .unwrap();
    assert!(other["id"].is_number());
    let missing = git
        .command(&work)
        .args(["clone", "-q", &server.url("/bob/blank.wiki.git"), "blank"])
        .output();
    assert!(!missing.success());
}

#[tokio::test]
async fn revisions_are_listed_compared_and_reverted_through_the_tools() {
    let (_server, owner, bob, repo) = start().await;
    let mut commits = Vec::new();
    for text in ["one\n", "one\ntwo\n"] {
        let made = owner
            .call(
                "write_wiki_page",
                json!({"repository": repo, "name": "Notes", "content": text}),
            )
            .await
            .unwrap();
        commits.push(made["commit"].as_str().unwrap().to_owned());
    }

    // Everybody reads the history of a public wiki; newest first, paged.
    let listed = bob
        .call(
            "list_wiki_revisions",
            json!({"repository": repo, "name": "Notes"}),
        )
        .await
        .unwrap();
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["commit"], commits[1]);
    assert_eq!(items[0]["summary"]["untrusted"], true);
    let first = bob
        .call(
            "list_wiki_revisions",
            json!({"repository": repo, "name": "Notes", "limit": 1}),
        )
        .await
        .unwrap();
    let next = first["next_cursor"].as_str().unwrap();
    let second = bob
        .call(
            "list_wiki_revisions",
            json!({"repository": repo, "name": "Notes", "limit": 1, "cursor": next}),
        )
        .await
        .unwrap();
    assert_eq!(second["items"][0]["commit"], commits[0]);
    assert_eq!(
        bob.call("list_wiki_revisions", json!({"repository": repo, "name": "Nope"}))
            .await
            .unwrap_err()["code"],
        "not_found"
    );

    // The old text, and the comparison.
    let old = bob
        .call(
            "get_wiki_page",
            json!({"repository": repo, "name": "Notes", "revision": commits[0]}),
        )
        .await
        .unwrap();
    assert_eq!(old["content"]["text"], "one\n");
    let diff = bob
        .call(
            "compare_wiki_revisions",
            json!({"repository": repo, "name": "Notes", "from": commits[0], "to": commits[1]}),
        )
        .await
        .unwrap();
    assert_eq!(diff["insertions"], 1);
    assert!(diff["diff"]["text"].as_str().unwrap().contains("+two"));

    // Reverting needs write access and makes a new commit.
    assert_eq!(
        bob.call(
            "revert_wiki_page",
            json!({"repository": repo, "name": "Notes", "revision": commits[0]})
        )
        .await
        .unwrap_err()["code"],
        "forbidden"
    );
    let reverted = owner
        .call(
            "revert_wiki_page",
            json!({"repository": repo, "name": "Notes", "revision": commits[0]}),
        )
        .await
        .unwrap();
    assert_eq!(reverted["page"]["content"]["text"], "one\n");
    assert!(reverted["commit"].is_string());
    let again = owner
        .call(
            "revert_wiki_page",
            json!({"repository": repo, "name": "Notes", "revision": commits[0]}),
        )
        .await
        .unwrap();
    assert!(again.get("commit").is_none());
}

#[tokio::test]
async fn the_text_of_a_wiki_is_searched() {
    let (_server, owner, bob, repo) = start().await;
    assert_eq!(
        bob.call("search_wiki", json!({"repository": repo, "query": "needle"}))
            .await
            .unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    for (name, text) in [
        ("Home", "a Needle\n"),
        ("Other", "nothing\n"),
        ("guide/Tools", "x\nneedle\n"),
    ] {
        owner
            .call(
                "write_wiki_page",
                json!({"repository": repo, "name": name, "content": text}),
            )
            .await
            .unwrap();
    }
    let hits = bob
        .call(
            "search_wiki",
            json!({"repository": repo, "query": "needle", "limit": 1}),
        )
        .await
        .unwrap();
    assert_eq!(hits["items"][0]["name"], "Home");
    assert_eq!(hits["items"][0]["lines"][0]["text"]["untrusted"], true);
    let next = hits["next_cursor"].as_str().unwrap();
    let rest = bob
        .call(
            "search_wiki",
            json!({"repository": repo, "query": "needle", "limit": 1, "cursor": next}),
        )
        .await
        .unwrap();
    assert_eq!(rest["items"][0]["name"], "guide/Tools");
    assert_eq!(rest["items"][0]["lines"][0]["line"], 2);
    assert_eq!(
        bob.call("search_wiki", json!({"repository": repo, "query": " "}))
            .await
            .unwrap_err()["code"],
        "invalid"
    );
}
