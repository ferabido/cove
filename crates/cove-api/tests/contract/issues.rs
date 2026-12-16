//! Issues, comments, labels, milestones and subscriptions (E09.7).

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // Labels.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/labels",
            &demo,
            "",
            Some(json!({"name": "bug", "color": "d73a4a", "description": "broken"})),
            a,
        )
        .await;
    let bug = body(&r)["id"].as_i64().unwrap();
    assert_eq!(body(&r)["color"], "d73a4a");
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/labels",
            &demo,
            "",
            Some(json!({"name": "ready", "color": "#00ff00"})),
            a,
        )
        .await;
    let ready = body(&r)["id"].as_i64().unwrap();
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/labels", &demo, "", None, a)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    let bug_id = bug.to_string();
    let label = [("owner", "alice"), ("repo", "demo"), ("id", bug_id.as_str())];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/labels/{id}",
        &label,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/labels/{id}",
            &label,
            "",
            Some(json!({"description": "something is broken"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["description"], "something is broken");

    // Milestones.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/milestones",
            &demo,
            "",
            Some(json!({"title": "v1", "description": "first", "due_on": "2027-01-31T00:00:00Z"})),
            a,
        )
        .await;
    let milestone = body(&r)["id"].as_i64().unwrap();
    assert_eq!(body(&r)["state"], "open");
    assert_eq!(body(&r)["due_on"], "2027-01-31T00:00:00Z");
    let milestone_id = milestone.to_string();
    let ms = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("id", milestone_id.as_str()),
    ];
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/milestones", &demo, "", None, a)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/milestones/{id}",
        &ms,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/milestones/{id}",
            &ms,
            "",
            Some(json!({"title": "v1.0", "state": "closed"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["state"], "closed");
    w.expect(
        200,
        "PATCH",
        "/repos/{owner}/{repo}/milestones/{id}",
        &ms,
        "",
        Some(json!({"state": "open"})),
        a,
    )
    .await;

    // Issues.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/issues",
            &demo,
            "",
            Some(
                json!({"title": "It breaks", "body": "steps to reproduce", "labels": [bug],
                "assignees": ["alice"], "milestone": milestone}),
            ),
            a,
        )
        .await;
    let issue = body(&r);
    assert_eq!(issue["number"], 1);
    assert_eq!(issue["state"], "open");
    assert_eq!(issue["labels"][0]["name"], "bug");
    assert_eq!(issue["assignee"]["login"], "alice");
    assert_eq!(issue["milestone"]["title"], "v1.0");
    assert_eq!(issue["repository"]["full_name"], "alice/demo");
    assert!(issue["pull_request"].is_null());
    let one = [("owner", "alice"), ("repo", "demo"), ("index", "1")];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/{index}",
        &one,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/issues", &demo, "", None, a)
        .await;
    assert_eq!(r.header("x-total-count"), Some("1"));
    assert!(!body(&r).as_array().unwrap().is_empty());
    assert!(body(&r)[0]["title"].as_str().unwrap().starts_with("It breaks"));
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues",
            &demo,
            "state=all&labels=bug&q=breaks&type=issues",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let r = w
        .expect(
            201,
            "PATCH",
            "/repos/{owner}/{repo}/issues/{index}",
            &one,
            "",
            Some(
                json!({"title": "It breaks again", "assignees": [], "milestone": 0,
                "due_date": "2027-02-01T00:00:00Z"}),
            ),
            a,
        )
        .await;
    assert_eq!(body(&r)["title"], "It breaks again");
    assert!(body(&r)["assignees"].as_array().unwrap().is_empty());
    assert!(body(&r)["milestone"].is_null());
    assert_eq!(body(&r)["due_date"], "2027-02-01T00:00:00Z");
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/deadline",
        &one,
        "",
        Some(json!({"due_date": null})),
        a,
    )
    .await;

    // Labels of the issue.
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/issues/{index}/labels",
            &one,
            "",
            Some(json!({"labels": ["ready"]})),
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    let r = w
        .expect(
            200,
            "PUT",
            "/repos/{owner}/{repo}/issues/{index}/labels",
            &one,
            "",
            Some(json!({"labels": [ready]})),
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    assert_eq!(body(&r)[0]["name"], "ready");
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/{index}/labels",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["name"], "ready");
    let with_label = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", "1"),
        ("id", &ready.to_string()),
    ];
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/labels/{id}",
        &with_label,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/labels",
        &one,
        "",
        Some(json!({"labels": [bug]})),
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/labels",
        &one,
        "",
        None,
        a,
    )
    .await;

    // Comments: Bob comments on Alice's issue, and edits and deletes his own comment.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/issues/{index}/comments",
            &one,
            "",
            Some(json!({"body": "I see it too"})),
            b,
        )
        .await;
    assert_eq!(body(&r)["user"]["login"], "bob");
    let comment_id = body(&r)["id"].as_i64().unwrap().to_string();
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/{index}/comments",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    assert_eq!(body(&r)[0]["body"], "I see it too");
    let c = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", "1"),
        ("id", comment_id.as_str()),
    ];
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/issues/{index}/comments/{id}",
            &c,
            "",
            Some(json!({"body": "I see it too, on Linux"})),
            b,
        )
        .await;
    assert_eq!(body(&r)["body"], "I see it too, on Linux");
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/comments/{id}",
        &c,
        "",
        None,
        b,
    )
    .await;

    // Subscriptions, lock and pin.
    let sub = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", "1"),
        ("user", "bob"),
    ];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/{index}/subscriptions/check",
        &one,
        "",
        None,
        b,
    )
    .await;
    let r = w
        .call(
            "PUT",
            "/repos/{owner}/{repo}/issues/{index}/subscriptions/{user}",
            &sub,
            "",
            None,
            b,
            cove_test::contract::Case {
                extra_statuses: vec![200, 201],
                ..Default::default()
            },
        )
        .await;
    assert!(r.status() == 200 || r.status() == 201);
    let r = w
        .call(
            "DELETE",
            "/repos/{owner}/{repo}/issues/{index}/subscriptions/{user}",
            &sub,
            "",
            None,
            b,
            cove_test::contract::Case {
                extra_statuses: vec![200, 201],
                ..Default::default()
            },
        )
        .await;
    assert!(r.status() == 200 || r.status() == 201);
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/issues/{index}/lock",
        &one,
        "",
        Some(json!({"lock_reason": "resolved"})),
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/lock",
        &one,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/pin",
        &one,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/pin",
        &one,
        "",
        None,
        a,
    )
    .await;

    // Closing and reopening.
    let r = w
        .expect(
            201,
            "PATCH",
            "/repos/{owner}/{repo}/issues/{index}",
            &one,
            "",
            Some(json!({"state": "closed"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["state"], "closed");
    assert!(body(&r)["closed_at"].is_string());
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/issues", &demo, "", None, a)
        .await;
    assert!(body(&r).as_array().unwrap().is_empty());
    w.expect(
        201,
        "PATCH",
        "/repos/{owner}/{repo}/issues/{index}",
        &one,
        "",
        Some(json!({"state": "open"})),
        a,
    )
    .await;

    // Search across repositories (E09.12): the caller's repositories, filtered by text and state; an
    // anonymous caller sees public repositories only.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/issues/search",
            &[],
            "q=breaks&state=all&type=issues",
            None,
            a,
        )
        .await;
    assert!(body(&r)[0]["title"].as_str().unwrap().starts_with("It breaks"));
    let r = w
        .expect(
            200,
            "GET",
            "/repos/issues/search",
            &[],
            "q=nothing-like-this&state=all",
            None,
            a,
        )
        .await;
    assert!(body(&r).as_array().unwrap().is_empty());
    w.expect(422, "GET", "/repos/issues/search", &[], "type=bogus", None, a)
        .await;
    w.expect(
        200,
        "GET",
        "/repos/issues/search",
        &[],
        "created=true&state=all&type=pulls",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/topics/search", &[], "q=rust", None, a)
        .await;
    assert!(body(&r).as_array().unwrap().is_empty());

    // Clean up what the section created, the milestone and the labels last.
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/milestones/{id}",
        &ms,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/labels/{id}",
        &label,
        "",
        None,
        a,
    )
    .await;
}
