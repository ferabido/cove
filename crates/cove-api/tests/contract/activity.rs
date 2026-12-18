//! Notifications, stars and watching (E09.10).

use std::time::Duration;

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // Stars.
    w.expect(404, "GET", "/user/starred/{owner}/{repo}", &demo, "", None, b)
        .await;
    w.expect(204, "PUT", "/user/starred/{owner}/{repo}", &demo, "", None, b)
        .await;
    w.expect(204, "GET", "/user/starred/{owner}/{repo}", &demo, "", None, b)
        .await;
    let r = w.expect(200, "GET", "/user/starred", &[], "", None, b).await;
    assert_eq!(body(&r)[0]["full_name"], "alice/demo");
    let r = w
        .expect(
            200,
            "GET",
            "/users/{username}/starred",
            &[("username", "bob")],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/stargazers", &demo, "", None, a)
        .await;
    assert_eq!(body(&r)[0]["login"], "bob");
    w.expect(204, "DELETE", "/user/starred/{owner}/{repo}", &demo, "", None, b)
        .await;

    // Watching (watching is the default for a repository one has not set otherwise).
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/subscription",
        &demo,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/subscription",
        &demo,
        "",
        None,
        b,
    )
    .await;
    let r = w
        .expect(
            200,
            "PUT",
            "/repos/{owner}/{repo}/subscription",
            &demo,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["subscribed"], true);
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/subscription",
        &demo,
        "",
        None,
        b,
    )
    .await;
    let r = w
        .expect(200, "GET", "/user/subscriptions", &[], "", None, b)
        .await;
    assert_eq!(body(&r)[0]["full_name"], "alice/demo");

    // Notifications: Bob comments on Alice's issue.
    let issue = [("owner", "alice"), ("repo", "demo"), ("index", "1")];
    w.send(
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/comments",
        &issue,
        "",
        Some(&json!({"body": "ping @alice"})),
        b,
    )
    .await;
    let mut threads = json!([]);
    for _ in 0..50 {
        let r = w.expect(200, "GET", "/notifications", &[], "", None, a).await;
        threads = body(&r);
        // The notification of the comment is made by a job; wait until it is there (a slower database
        // shows the notification of the pull request alone first).
        if threads
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["subject"]["type"] == "Issue")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let thread = threads
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["subject"]["type"] == "Issue")
        .unwrap_or(&threads[0]);
    assert_eq!(thread["subject"]["type"], "Issue", "{threads}");
    assert_eq!(thread["unread"], true);
    assert_eq!(thread["repository"]["full_name"], "alice/demo");
    let id = thread["id"].as_i64().unwrap().to_string();
    let one = [("id", id.as_str())];
    let r = w.expect(200, "GET", "/notifications/new", &[], "", None, a).await;
    assert!(body(&r)["new"].as_i64().unwrap() >= 1);
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/notifications",
        &demo,
        "",
        None,
        a,
    )
    .await;
    w.expect(200, "GET", "/notifications/threads/{id}", &one, "", None, a)
        .await;
    let r = w
        .expect(
            205,
            "PATCH",
            "/notifications/threads/{id}",
            &one,
            "to-status=read",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["unread"], false);
    w.expect(
        205,
        "PUT",
        "/repos/{owner}/{repo}/notifications",
        &demo,
        "",
        None,
        a,
    )
    .await;
    w.expect(205, "PUT", "/notifications", &[], "", None, a).await;
    let r = w.expect(200, "GET", "/notifications", &[], "", None, a).await;
    assert!(body(&r).as_array().unwrap().is_empty());
}
