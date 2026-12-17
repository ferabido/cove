//! Hooks, statuses, branch protection and forks (E09.9).

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let root = w.root.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let rt = Auth::Token(&root);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // Repository hooks, as Woodpecker creates them.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/hooks",
            &demo,
            "",
            Some(json!({"type": "gitea", "active": true,
                "events": ["push", "create", "pull_request"],
                "config": {"url": "https://ci.example.org/api/hook?access_token=x", "content_type": "json",
                    "secret": "s3cret"}})),
            a,
        )
        .await;
    let hook = body(&r);
    assert_eq!(hook["type"], "gitea");
    assert_eq!(hook["config"]["content_type"], "json");
    assert_eq!(hook["config"].get("secret"), None, "the secret is not shown");
    let hook_id = hook["id"].as_i64().unwrap().to_string();
    let with_id = [("owner", "alice"), ("repo", "demo"), ("id", hook_id.as_str())];
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/hooks", &demo, "", None, a)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/hooks/{id}",
        &with_id,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/hooks/{id}",
            &with_id,
            "",
            Some(json!({"active": false, "events": ["push"], "branch_filter": "main"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["active"], false);
    assert_eq!(body(&r)["branch_filter"], "main");
    assert_eq!(body(&r)["events"], json!(["push"]));
    w.expect(
        204,
        "POST",
        "/repos/{owner}/{repo}/hooks/{id}/tests",
        &with_id,
        "",
        None,
        a,
    )
    .await;
    // Unknown types are refused (Slack and the like are formats, E12.8); Bob may not read the hooks.
    let r = w
        .send(
            "POST",
            "/repos/{owner}/{repo}/hooks",
            &demo,
            "",
            Some(&json!({"type": "irc", "config": {"url": "https://example.org/x"}})),
            a,
        )
        .await;
    assert_eq!(r.status(), 422);
    let r = w
        .send("GET", "/repos/{owner}/{repo}/hooks", &demo, "", None, b)
        .await;
    assert!(r.status() == 403 || r.status() == 404);
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/hooks/{id}",
        &with_id,
        "",
        None,
        a,
    )
    .await;

    // Organization and system hooks.
    let acme = [("org", "acme")];
    let r = w
        .expect(
            201,
            "POST",
            "/orgs/{org}/hooks",
            &acme,
            "",
            Some(json!({"type": "gitea", "events": ["*"], "config": {"url": "https://ci.example.org/org"}})),
            a,
        )
        .await;
    let org_hook = body(&r)["id"].as_i64().unwrap().to_string();
    let org_vars = [("org", "acme"), ("id", org_hook.as_str())];
    w.expect(200, "GET", "/orgs/{org}/hooks", &acme, "", None, a)
        .await;
    w.expect(200, "GET", "/orgs/{org}/hooks/{id}", &org_vars, "", None, a)
        .await;
    w.expect(
        200,
        "PATCH",
        "/orgs/{org}/hooks/{id}",
        &org_vars,
        "",
        Some(json!({"active": false})),
        a,
    )
    .await;
    w.expect(204, "DELETE", "/orgs/{org}/hooks/{id}", &org_vars, "", None, a)
        .await;
    let r = w
        .expect(
            201,
            "POST",
            "/admin/hooks",
            &[],
            "",
            Some(
                json!({"type": "gitea", "events": ["push"], "config": {"url": "https://ci.example.org/all"}}),
            ),
            rt,
        )
        .await;
    let system_hook = body(&r)["id"].as_i64().unwrap().to_string();
    let sys = [("id", system_hook.as_str())];
    w.expect(200, "GET", "/admin/hooks", &[], "", None, rt).await;
    w.expect(200, "GET", "/admin/hooks/{id}", &sys, "", None, rt)
        .await;
    w.expect(
        200,
        "PATCH",
        "/admin/hooks/{id}",
        &sys,
        "",
        Some(json!({"active": false})),
        rt,
    )
    .await;
    let r = w.send("GET", "/admin/hooks", &[], "", None, a).await;
    assert_eq!(r.status(), 403);
    w.expect(204, "DELETE", "/admin/hooks/{id}", &sys, "", None, rt)
        .await;

    // Statuses: the CI reports back on a commit.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/branches/{branch}",
            &[("owner", "alice"), ("repo", "demo"), ("branch", "main")],
            "",
            None,
            a,
        )
        .await;
    let sha = body(&r)["commit"]["id"].as_str().unwrap().to_owned();
    let on_commit = [("owner", "alice"), ("repo", "demo"), ("sha", sha.as_str())];
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/statuses/{sha}",
            &on_commit,
            "",
            Some(json!({"state": "pending", "context": "ci/woodpecker/push/build",
                "description": "Pipeline is pending", "target_url": "https://ci.example.org/repos/1/pipeline/1"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["status"], "pending");
    assert_eq!(body(&r)["creator"]["login"], "alice");
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/statuses/{sha}",
        &on_commit,
        "",
        Some(json!({"state": "success", "context": "ci/woodpecker/push/build"})),
        a,
    )
    .await;
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/statuses/{sha}",
        &on_commit,
        "",
        Some(json!({"state": "failure", "context": "ci/lint"})),
        a,
    )
    .await;
    let r = w
        .send(
            "POST",
            "/repos/{owner}/{repo}/statuses/{sha}",
            &on_commit,
            "",
            Some(&json!({"state": "bogus"})),
            a,
        )
        .await;
    assert_eq!(r.status(), 422);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/statuses/{sha}",
            &on_commit,
            "",
            None,
            a,
        )
        .await;
    assert!(body(&r).as_array().unwrap().len() >= 2);
    let by_ref = [("owner", "alice"), ("repo", "demo"), ("ref", "main")];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/commits/{ref}/statuses",
            &by_ref,
            "state=failure",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/commits/{ref}/status",
            &by_ref,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["state"], "failure");
    assert_eq!(body(&r)["sha"], sha);
    assert_eq!(body(&r)["statuses"].as_array().unwrap().len(), 2);
    assert_eq!(body(&r)["repository"]["full_name"], "alice/demo");

    // Branch protection.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/branch_protections",
            &demo,
            "",
            Some(
                json!({"rule_name": "main", "enable_push": true, "enable_push_whitelist": true,
                "push_whitelist_usernames": ["alice"], "required_approvals": 1,
                "enable_status_check": true, "status_check_contexts": ["ci/woodpecker/push/build"],
                "block_on_rejected_reviews": true}),
            ),
            a,
        )
        .await;
    let rule = body(&r);
    assert_eq!(rule["rule_name"], "main");
    assert_eq!(rule["enable_push_whitelist"], true);
    assert_eq!(rule["push_whitelist_usernames"], json!(["alice"]));
    assert_eq!(rule["required_approvals"], 1);
    assert_eq!(rule["status_check_contexts"], json!(["ci/woodpecker/push/build"]));
    let main_rule = [("owner", "alice"), ("repo", "demo"), ("name", "main")];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/branch_protections",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/branch_protections/{name}",
        &main_rule,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/branch_protections/{name}",
            &main_rule,
            "",
            Some(json!({"enable_push": false, "required_approvals": 2, "enable_status_check": false})),
            a,
        )
        .await;
    assert_eq!(body(&r)["enable_push"], false);
    assert_eq!(body(&r)["required_approvals"], 2);
    assert_eq!(body(&r)["enable_status_check"], false);
    let r = w
        .send(
            "POST",
            "/repos/{owner}/{repo}/branch_protections",
            &demo,
            "",
            Some(&json!({"rule_name": "release/*", "block_on_official_review_requests": true})),
            a,
        )
        .await;
    assert_eq!(r.status(), 422, "an unsupported protection is refused");
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/branch_protections/{name}",
        &main_rule,
        "",
        None,
        a,
    )
    .await;

    // Forks: Bob forks Alice's repository.
    let r = w
        .expect(
            202,
            "POST",
            "/repos/{owner}/{repo}/forks",
            &demo,
            "",
            Some(json!({})),
            b,
        )
        .await;
    assert_eq!(body(&r)["full_name"], "bob/demo");
    assert_eq!(body(&r)["fork"], true);
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/forks", &demo, "", None, a)
        .await;
    assert_eq!(body(&r)[0]["full_name"], "bob/demo");
    let r = w
        .send(
            "GET",
            "/repos/{owner}/{repo}",
            &[("owner", "bob"), ("repo", "demo")],
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["parent"]["full_name"], "alice/demo");
    let r = w.send("GET", "/repos/{owner}/{repo}", &demo, "", None, a).await;
    let id = body(&r)["id"].as_i64().unwrap().to_string();
    let r = w
        .expect(200, "GET", "/repositories/{id}", &[("id", &id)], "", None, a)
        .await;
    assert_eq!(body(&r)["full_name"], "alice/demo");
    w.expect(404, "GET", "/repositories/{id}", &[("id", "999999")], "", None, a)
        .await;
    let r = w.send("GET", "/repos/{owner}/{repo}", &demo, "", None, a).await;
    assert_eq!(body(&r)["forks_count"], 1);
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}",
        &[("owner", "bob"), ("repo", "demo")],
        "",
        None,
        b,
    )
    .await;

    // OAuth2 applications of the user (what a CI server is registered as).
    let r = w
        .expect(
            201,
            "POST",
            "/user/applications/oauth2",
            &[],
            "",
            Some(
                json!({"name": "Woodpecker", "redirect_uris": ["http://localhost:8000/authorize"],
                "confidential_client": true}),
            ),
            a,
        )
        .await;
    let app = body(&r);
    assert!(!app["client_secret"].as_str().unwrap().is_empty());
    let id = app["id"].as_i64().unwrap().to_string();
    let one = [("id", id.as_str())];
    let r = w
        .expect(200, "GET", "/user/applications/oauth2", &[], "", None, a)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    assert_eq!(body(&r)[0]["client_secret"], "");
    let r = w
        .expect(200, "GET", "/user/applications/oauth2/{id}", &one, "", None, a)
        .await;
    assert_eq!(body(&r)["confidential_client"], true);
    w.expect(
        200,
        "PATCH",
        "/user/applications/oauth2/{id}",
        &one,
        "",
        Some(json!({"name": "Woodpecker CI"})),
        a,
    )
    .await;
    w.expect(404, "GET", "/user/applications/oauth2/{id}", &one, "", None, b)
        .await;
    w.expect(
        422,
        "POST",
        "/user/applications/oauth2",
        &[],
        "",
        Some(json!({"name": "Plain", "redirect_uris": ["http://example.org/cb"]})),
        a,
    )
    .await;
    w.expect(204, "DELETE", "/user/applications/oauth2/{id}", &one, "", None, a)
        .await;
}
