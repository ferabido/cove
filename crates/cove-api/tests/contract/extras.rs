//! Reactions, time tracking, stopwatches, dependencies, pins and templates of issues (E09.13).

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let a = Auth::Token(&alice);
    let demo = [("owner", "alice"), ("repo", "demo")];
    let mut numbers = Vec::new();
    for title in ["extras one", "extras two"] {
        let r = w
            .expect(
                201,
                "POST",
                "/repos/{owner}/{repo}/issues",
                &demo,
                "",
                Some(json!({"title": title})),
                a,
            )
            .await;
        numbers.push(body(&r)["number"].as_i64().unwrap().to_string());
    }
    let one = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", numbers[0].as_str()),
    ];
    let two = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", numbers[1].as_str()),
    ];

    // Reactions on the issue.
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/reactions",
        &one,
        "",
        Some(json!({"content": "+1"})),
        a,
    )
    .await;
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/reactions",
        &one,
        "",
        Some(json!({"content": "+1"})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/{index}/reactions",
            &one,
            "",
            None,
            a,
        )
        .await;
    let list = body(&r);
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["content"], "+1");
    assert_eq!(list[0]["user"]["login"], "alice");
    w.expect(
        200,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/reactions",
        &one,
        "",
        Some(json!({"content": "+1"})),
        a,
    )
    .await;
    w.expect(
        403,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/reactions",
        &one,
        "",
        Some(json!({"content": "nonsense"})),
        a,
    )
    .await;

    // Reactions on a comment.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/issues/{index}/comments",
            &one,
            "",
            Some(json!({"body": "a comment"})),
            a,
        )
        .await;
    let comment = body(&r)["id"].as_i64().unwrap().to_string();
    let on_comment = [("owner", "alice"), ("repo", "demo"), ("id", comment.as_str())];
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/comments/{id}/reactions",
        &on_comment,
        "",
        Some(json!({"content": "heart"})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/comments/{id}/reactions",
            &on_comment,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["content"], "heart");
    w.expect(
        200,
        "DELETE",
        "/repos/{owner}/{repo}/issues/comments/{id}/reactions",
        &on_comment,
        "",
        Some(json!({"content": "heart"})),
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/issues/comments/{id}/reactions",
        &[("owner", "alice"), ("repo", "demo"), ("id", "99999")],
        "",
        None,
        a,
    )
    .await;

    // Time tracking.
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/issues/{index}/times",
            &one,
            "",
            Some(json!({"time": 90})),
            a,
        )
        .await;
    let entry = body(&r)["id"].as_i64().unwrap().to_string();
    assert_eq!(body(&r)["time"], 90);
    assert_eq!(body(&r)["user_name"], "alice");
    w.expect(
        400,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/times",
        &one,
        "",
        Some(json!({"time": 0})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/{index}/times",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let entry_path = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", numbers[0].as_str()),
        ("id", entry.as_str()),
    ];
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/times/{id}",
        &entry_path,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/times",
        &one,
        "",
        Some(json!({"time": 5})),
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/times",
        &one,
        "",
        None,
        a,
    )
    .await;

    // Stopwatch.
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/start",
        &one,
        "",
        None,
        a,
    )
    .await;
    let r = w.expect(200, "GET", "/user/stopwatches", &[], "", None, a).await;
    assert_eq!(body(&r)[0]["issue_index"].to_string(), numbers[0]);
    w.expect(
        409,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/start",
        &two,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/stop",
        &one,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/start",
        &one,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/stopwatch/delete",
        &one,
        "",
        None,
        a,
    )
    .await;

    // Dependencies and blocks.
    let other = json!({"owner": "alice", "repo": "demo", "index": numbers[1].parse::<i64>().unwrap()});
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/dependencies",
        &one,
        "",
        Some(other.clone()),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/{index}/dependencies",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["title"], "extras two");
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/{index}/blocks",
            &two,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["title"], "extras one");
    w.expect(
        200,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/dependencies",
        &one,
        "",
        Some(other.clone()),
        a,
    )
    .await;
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/blocks",
        &one,
        "",
        Some(other.clone()),
        a,
    )
    .await;
    w.expect(
        200,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/blocks",
        &one,
        "",
        Some(other),
        a,
    )
    .await;

    // Pins.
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
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/pin",
        &two,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/pinned",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["title"], "extras one");
    let moving = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", numbers[1].as_str()),
        ("position", "1"),
    ];
    w.expect(
        204,
        "PATCH",
        "/repos/{owner}/{repo}/issues/{index}/pin/{position}",
        &moving,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/pinned",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["title"], "extras two");
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/pulls/pinned",
        &demo,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/new_pin_allowed",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["issues"], true);
    for one_or_two in [&one, &two] {
        w.expect(
            204,
            "DELETE",
            "/repos/{owner}/{repo}/issues/{index}/pin",
            one_or_two,
            "",
            None,
            a,
        )
        .await;
    }

    // Templates.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issue_templates",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert!(body(&r).is_array());
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issue_config",
            &demo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["blank_issues_enabled"], true);
}
