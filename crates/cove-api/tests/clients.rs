//! Client flows (E09.5), in the test process. The `tea` client and the Gitea SDK are not installed on
//! every machine, so this test replays what they send (their User-Agent, `Authorization: token`, the
//! version probe, the calls of `tea repos create` and `tea repos list`) and then uses plain git on the
//! repository the API created. The real programs run in CI (`scripts/api-smoke.sh`).

mod support;

use cove_test::GitClient;
use serde_json::json;
use support::{World, body};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tea_session_creates_lists_and_clones_a_repository() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let w = World::start().await;
    let c = &w.client;
    let call = |method: &str, path: &str, payload: Option<serde_json::Value>| {
        let mut request = c
            .reqwest()
            .request(method.parse().unwrap(), c.url(&format!("/api/v1{path}")))
            .header("user-agent", "tea/0.9.2")
            .header("authorization", format!("token {}", w.alice));
        if let Some(payload) = payload {
            request = request.json(&payload);
        }
        c.send(request)
    };

    // `tea login add`: the version probe and the user check.
    let r = call("GET", "/version", None).await;
    assert_eq!(r.status(), 200);
    let r = call("GET", "/user", None).await;
    assert_eq!(body(&r)["login"], "alice");

    // `tea repos create`.
    let r = call(
        "POST",
        "/user/repos",
        Some(
            json!({"name": "from-tea", "description": "made by tea", "private": false, "auto_init": true,
            "default_branch": "main", "readme": "Default", "trust_model": "default"}),
        ),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let created = body(&r);

    // `tea repos list`: pages of 30 until a page comes back short.
    let r = call("GET", "/user/repos?page=1&limit=30", None).await;
    assert_eq!(r.status(), 200);
    let listed = body(&r);
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["full_name"], "alice/from-tea");
    assert_eq!(listed[0]["clone_url"], created["clone_url"]);

    // The clone URL the API names works with git, with the token as the password.
    let clone_url =
        created["clone_url"]
            .as_str()
            .unwrap()
            .replacen("http://", &format!("http://alice:{}@", w.alice), 1);
    let work = git.env().work_dir().to_owned();
    git.run(&work, ["clone", "-q", clone_url.as_str(), "clone"]);
    let clone = work.join("clone");
    assert!(clone.join("README.md").is_file());
    // A push goes back, and the API sees it.
    std::fs::write(clone.join("note.txt"), "pushed\n").unwrap();
    git.run(&clone, ["add", "-A"]);
    git.run(&clone, ["commit", "-q", "-m", "Add a note"]);
    git.run(&clone, ["push", "-q", "origin", "main"]);
    let r = call("GET", "/repos/alice/from-tea/raw/note.txt", None).await;
    assert_eq!(r.text(), "pushed\n");
    let r = call("GET", "/repos/alice/from-tea/commits?limit=1", None).await;
    assert_eq!(body(&r)[0]["commit"]["message"], "Add a note");
    w.server.shutdown().await;
}

/// What `tea issues create`, `tea comment`, `tea pulls create` and `tea pulls merge` send: Go clients write
/// `null` for every empty value, and `tea` sends `[0]` for no labels and `[""]` for no assignees.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tea_session_creates_an_issue_comments_and_merges_a_pull_request() {
    let Some(git) = GitClient::find() else {
        return;
    };
    let w = World::start().await;
    let c = &w.client;
    let call = |method: &str, path: &str, payload: Option<serde_json::Value>| {
        let mut request = c
            .reqwest()
            .request(method.parse().unwrap(), c.url(&format!("/api/v1{path}")))
            .header("user-agent", "tea/0.9.2")
            .header("authorization", format!("token {}", w.alice));
        if let Some(payload) = payload {
            request = request.json(&payload);
        }
        c.send(request)
    };
    let r = call(
        "POST",
        "/user/repos",
        Some(json!({"name": "work", "private": false, "auto_init": true, "default_branch": "main"})),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let clone_url =
        body(&r)["clone_url"]
            .as_str()
            .unwrap()
            .replacen("http://", &format!("http://alice:{}@", w.alice), 1);

    // `tea issues create`.
    let r = call(
        "POST",
        "/repos/alice/work/issues",
        Some(
            json!({"title": "Something is wrong", "body": "details", "assignees": null, "labels": null,
            "milestone": 0, "due_date": null, "closed": false, "ref": ""}),
        ),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    assert_eq!(body(&r)["number"], 1);
    // `tea comment`.
    let r = call(
        "POST",
        "/repos/alice/work/issues/1/comments",
        Some(json!({"body": "I am on it"})),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    // `tea issues list`.
    let r = call(
        "GET",
        "/repos/alice/work/issues?state=open&type=issues&page=1&limit=30",
        None,
    )
    .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    // `tea issues close`.
    let r = call(
        "PATCH",
        "/repos/alice/work/issues/1",
        Some(json!({"state": "closed"})),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());

    // A branch pushed with git, then `tea pulls create` and `tea pulls merge`.
    let work = git.env().work_dir().to_owned();
    git.run(&work, ["clone", "-q", clone_url.as_str(), "clone"]);
    let clone = work.join("clone");
    git.run(&clone, ["switch", "-q", "-c", "topic"]);
    std::fs::write(clone.join("topic.txt"), "topic\n").unwrap();
    git.run(&clone, ["add", "-A"]);
    git.run(&clone, ["commit", "-q", "-m", "Add a topic"]);
    git.run(&clone, ["push", "-q", "origin", "topic"]);
    let r = call(
        "POST",
        "/repos/alice/work/pulls",
        Some(
            json!({"title": "Add a topic", "head": "topic", "base": "main", "body": "",
            "assignees": null, "labels": null, "milestone": 0, "due_date": null}),
        ),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let number = body(&r)["number"].as_i64().unwrap();
    let r = call(
        "POST",
        &format!("/repos/alice/work/pulls/{number}/merge"),
        Some(
            json!({"Do": "squash", "MergeMessageField": "", "MergeTitleField": "",
            "delete_branch_after_merge": false, "force_merge": false, "head_commit_id": "",
            "merge_when_checks_succeed": false}),
        ),
    )
    .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let r = call("GET", &format!("/repos/alice/work/pulls/{number}"), None).await;
    assert_eq!(body(&r)["merged"], true);
    let r = call("GET", "/repos/alice/work/raw/topic.txt", None).await;
    assert_eq!(r.text(), "topic\n");
    w.server.shutdown().await;
}

/// What Renovate's Gitea platform sends to find its repositories and read one (its documented call order:
/// version, user, repository search, repository, branch, file, labels, pull request list), and what a Gitea
/// IDE plugin (JetBrains, VS Code) asks first (user, organizations, repositories). Replayed in the test
/// process; the real programs are not run here (docs/integrations.md lists what has been run).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn renovate_and_ide_plugins_find_and_read_a_repository() {
    let w = World::start().await;
    let c = &w.client;
    let call = |method: &str, path: &str, payload: Option<serde_json::Value>, agent: &str| {
        let mut request = c
            .reqwest()
            .request(method.parse().unwrap(), c.url(&format!("/api/v1{path}")))
            .header("user-agent", agent)
            .header("authorization", format!("token {}", w.alice));
        if let Some(payload) = payload {
            request = request.json(&payload);
        }
        c.send(request)
    };
    let renovate = "RenovateBot/39.0 (https://github.com/renovatebot/renovate)";
    call(
        "POST",
        "/user/repos",
        Some(json!({"name": "dep-app", "private": true, "auto_init": true, "default_branch": "main", "readme": "Default"})),
        renovate,
    )
    .await;

    let r = call("GET", "/version", None, renovate).await;
    assert_eq!(r.status(), 200);
    assert!(body(&r)["version"].as_str().unwrap().starts_with("1.24"));
    let r = call("GET", "/user", None, renovate).await;
    assert_eq!(body(&r)["login"], "alice");
    // Autodiscovery: the search with the user's id, paged.
    let uid = body(&r)["id"].as_i64().unwrap();
    let r = call(
        "GET",
        &format!("/repos/search?uid={uid}&archived=false&limit=50&page=1"),
        None,
        renovate,
    )
    .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    assert!(
        body(&r)["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["full_name"] == "alice/dep-app")
    );
    for path in [
        "/repos/alice/dep-app",
        "/repos/alice/dep-app/branches/main",
        "/repos/alice/dep-app/contents/README.md?ref=main",
        "/repos/alice/dep-app/labels?limit=50",
        "/repos/alice/dep-app/pulls?state=open&sort=recentupdate&limit=50",
        "/repos/alice/dep-app/issues?state=open&type=issues&limit=50",
        "/repos/alice/dep-app/git/refs?limit=50",
    ] {
        let r = call("GET", path, None, renovate).await;
        assert_eq!(r.status(), 200, "{path}: {}", r.text());
    }

    // An IDE plugin: the user, their organizations and their repositories.
    let ide = "Gitea-IntelliJ-Plugin/1.0";
    for path in [
        "/user",
        "/user/orgs",
        "/user/repos?limit=50&page=1",
        "/repos/alice/dep-app/issues?state=all",
    ] {
        let r = call("GET", path, None, ide).await;
        assert_eq!(r.status(), 200, "{path}: {}", r.text());
    }
    w.server.shutdown().await;
}
