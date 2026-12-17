//! Remaining operations (E09.16): languages, the issue timeline, e-mail addresses and the instance settings.

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let a = Auth::Token(&alice);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // Instance settings.
    let r = w
        .expect(200, "GET", "/settings/ui", &[], "", None, Auth::None)
        .await;
    assert!(
        body(&r)["allowed_reactions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "+1")
    );
    let r = w
        .expect(200, "GET", "/settings/repository", &[], "", None, Auth::None)
        .await;
    assert_eq!(body(&r)["stars_disabled"], false);
    let r = w
        .expect(200, "GET", "/settings/attachment", &[], "", None, Auth::None)
        .await;
    assert_eq!(body(&r)["enabled"], true);

    // Languages (none computed yet in the test: an object, possibly empty).
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/languages", &demo, "", None, a)
        .await;
    assert!(body(&r).is_object());

    // The timeline of an issue holds its comments.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/issues",
            &demo,
            "",
            Some(json!({"title": "timeline"})),
            a,
        )
        .await;
    let number = body(&r)["number"].as_i64().unwrap().to_string();
    let issue = [("owner", "alice"), ("repo", "demo"), ("index", number.as_str())];
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/comments",
        &issue,
        "",
        Some(json!({"body": "first"})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/{index}/timeline",
            &issue,
            "",
            None,
            a,
        )
        .await;
    let timeline = body(&r);
    assert!(
        timeline
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "comment" && e["body"] == "first" && e["user"]["login"] == "alice"),
        "{timeline}"
    );

    // E-mail addresses.
    let r = w.expect(200, "GET", "/user/emails", &[], "", None, a).await;
    let list = body(&r);
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .any(|e| e["primary"] == true && e["username"] == "alice"),
        "{list}"
    );
    let r = w
        .expect(
            201,
            "POST",
            "/user/emails",
            &[],
            "",
            Some(json!({"emails": ["alice.second@example.org"]})),
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["email"], "alice.second@example.org");
    assert_eq!(body(&r)[0]["verified"], false);
    w.expect(
        204,
        "DELETE",
        "/user/emails",
        &[],
        "",
        Some(json!({"emails": ["alice.second@example.org"]})),
        a,
    )
    .await;
    w.expect(
        404,
        "DELETE",
        "/user/emails",
        &[],
        "",
        Some(json!({"emails": ["nobody@example.org"]})),
        a,
    )
    .await;
    w.expect(401, "GET", "/user/emails", &[], "", None, Auth::None)
        .await;
}
