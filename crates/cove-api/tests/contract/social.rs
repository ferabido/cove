//! Activity feeds, the heatmap, following and topics (E09.14).

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let demo = [("owner", "alice"), ("repo", "demo")];
    let by_alice = [("username", "alice")];

    // Activity: Alice created repositories and issues earlier in this run.
    let r = w
        .expect(
            200,
            "GET",
            "/users/{username}/activities/feeds",
            &by_alice,
            "",
            None,
            a,
        )
        .await;
    let feed = body(&r);
    assert!(!feed.as_array().unwrap().is_empty(), "{feed}");
    assert!(
        feed[0]["op_type"].is_string() && feed[0]["act_user"]["login"] == "alice",
        "{feed}"
    );
    assert_eq!(feed[0]["user_id"], feed[0]["act_user_id"]);
    w.expect(
        200,
        "GET",
        "/users/{username}/activities/feeds",
        &by_alice,
        "date=2001-01-01&limit=5",
        None,
        a,
    )
    .await;
    w.expect(
        422,
        "GET",
        "/users/{username}/activities/feeds",
        &by_alice,
        "date=yesterday",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/users/{username}/activities/feeds",
        &[("username", "nobody")],
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/activities/feeds",
            &demo,
            "",
            None,
            b,
        )
        .await;
    assert!(
        body(&r)
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["repo"]["full_name"] == "alice/demo")
    );
    w.expect(
        200,
        "GET",
        "/orgs/{org}/activities/feeds",
        &[("org", "acme")],
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/users/{username}/heatmap", &by_alice, "", None, a)
        .await;
    let days = body(&r);
    assert!(
        days[0]["timestamp"].is_i64() && days[0]["contributions"].as_i64().unwrap() > 0,
        "{days}"
    );

    // Following.
    w.expect(404, "GET", "/user/following/{username}", &by_alice, "", None, b)
        .await;
    w.expect(204, "PUT", "/user/following/{username}", &by_alice, "", None, b)
        .await;
    w.expect(204, "PUT", "/user/following/{username}", &by_alice, "", None, b)
        .await;
    w.expect(204, "GET", "/user/following/{username}", &by_alice, "", None, b)
        .await;
    w.expect(
        403,
        "PUT",
        "/user/following/{username}",
        &[("username", "bob")],
        "",
        None,
        b,
    )
    .await;
    w.expect(
        404,
        "PUT",
        "/user/following/{username}",
        &[("username", "nobody")],
        "",
        None,
        b,
    )
    .await;
    let r = w.expect(200, "GET", "/user/following", &[], "", None, b).await;
    assert_eq!(body(&r)[0]["login"], "alice");
    let r = w.expect(200, "GET", "/user/followers", &[], "", None, a).await;
    assert_eq!(body(&r)[0]["login"], "bob");
    w.expect(200, "GET", "/users/{username}/followers", &by_alice, "", None, b)
        .await;
    let r = w
        .expect(
            200,
            "GET",
            "/users/{username}/following",
            &[("username", "bob")],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["login"], "alice");
    w.expect(
        204,
        "GET",
        "/users/{username}/following/{target}",
        &[("username", "bob"), ("target", "alice")],
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/users/{username}/following/{target}",
        &[("username", "alice"), ("target", "bob")],
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/user/following/{username}",
        &by_alice,
        "",
        None,
        b,
    )
    .await;
    w.expect(404, "GET", "/user/following/{username}", &by_alice, "", None, b)
        .await;

    // Topics.
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/topics",
        &demo,
        "",
        Some(json!({"topics": ["Rust", "cli"]})),
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/topics", &demo, "", None, b)
        .await;
    assert_eq!(body(&r)["topics"], json!(["cli", "rust"]));
    w.expect(
        422,
        "PUT",
        "/repos/{owner}/{repo}/topics",
        &demo,
        "",
        Some(json!({"topics": ["no good"]})),
        a,
    )
    .await;
    w.expect(
        403,
        "PUT",
        "/repos/{owner}/{repo}/topics",
        &demo,
        "",
        Some(json!({"topics": ["x"]})),
        b,
    )
    .await;
    let with_topic = [("owner", "alice"), ("repo", "demo"), ("topic", "zig")];
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/topics/{topic}",
        &with_topic,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}", &demo, "", None, b)
        .await;
    assert_eq!(body(&r)["topics"], json!(["cli", "rust", "zig"]));
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/topics/{topic}",
        &with_topic,
        "",
        None,
        a,
    )
    .await;
    let r = w.expect(200, "GET", "/topics/search", &[], "q=ru", None, b).await;
    assert_eq!(body(&r)[0]["topic_name"], "rust");
    assert_eq!(body(&r)[0]["repo_count"], 1);
    w.expect(400, "GET", "/topics/search", &[], "", None, b).await;
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/topics",
        &demo,
        "",
        Some(json!({"topics": []})),
        a,
    )
    .await;
}
