//! Pull requests, their reviews and review requests (E09.8).

use cove_test::contract::Case;
use serde_json::json;

use crate::b64;
use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // A branch with a change, started by the contents API.
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/contents/{filepath}",
        &[("owner", "alice"), ("repo", "demo"), ("filepath", "feature.txt")],
        "",
        Some(json!({"content": b64("one\ntwo\n"), "message": "Add the feature",
            "branch": "main", "new_branch": "feature"})),
        a,
    )
    .await;

    // Create.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/pulls",
            &demo,
            "",
            Some(json!({"title": "Add the feature", "body": "please merge", "head": "feature", "base": "main"})),
            a,
        )
        .await;
    let pull = body(&r);
    let number = pull["number"].as_i64().unwrap();
    assert_eq!(pull["state"], "open");
    assert_eq!(pull["merged"], false);
    assert_eq!(pull["head"]["ref"], "feature");
    assert_eq!(pull["base"]["ref"], "main");
    assert_eq!(pull["base"]["repo"]["full_name"], "alice/demo");
    assert_eq!(pull["user"]["login"], "alice");
    let head_sha = pull["head"]["sha"].as_str().unwrap().to_owned();
    assert_eq!(head_sha.len(), 40);
    let index = number.to_string();
    let one = [("owner", "alice"), ("repo", "demo"), ("index", index.as_str())];

    // Read.
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/pulls", &demo, "", None, a)
        .await;
    assert_eq!(r.header("x-total-count"), Some("1"));
    assert_eq!(body(&r)[0]["number"], number);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls/{index}",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["title"], "Add the feature");
    // The issue API shows it as an issue with the pull request's meta.
    let r = w
        .send("GET", "/repos/{owner}/{repo}/issues/{index}", &one, "", None, a)
        .await;
    assert_eq!(body(&r)["pull_request"]["merged"], false);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls/{base}/{head}",
            &[
                ("owner", "alice"),
                ("repo", "demo"),
                ("base", "main"),
                ("head", "feature"),
            ],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["number"], number);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls/{index}/commits",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    assert_eq!(body(&r)[0]["sha"], head_sha);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls/{index}/files",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["filename"], "feature.txt");
    assert_eq!(body(&r)[0]["status"], "added");
    assert_eq!(body(&r)[0]["additions"], 2);
    let diff_vars = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", index.as_str()),
        ("diffType", "diff"),
    ];
    // The operation's path is `{index}.{diffType}`: fill the template by hand.
    let path = format!("/repos/alice/demo/pulls/{number}.diff");
    let r = w.send("GET", &path, &[], "", None, a).await;
    assert_eq!(r.status(), 200);
    assert!(r.text().contains("+++ b/feature.txt"), "{}", r.text());
    assert!(r.text().contains("+one"));
    let r = w
        .send(
            "GET",
            &format!("/repos/alice/demo/pulls/{number}.patch"),
            &[],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(r.status(), 200);
    // The description's schema is a string: the text is a download as far as the check goes.
    w.contract.check(
        "GET",
        "/repos/{owner}/{repo}/pulls/{index}.{diffType}",
        None,
        200,
        r.body(),
        &Case {
            schema: Some(json!({"type": "file"})),
            ..Case::default()
        },
    );
    let _ = diff_vars;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/pulls/{index}/merge",
        &one,
        "",
        None,
        a,
    )
    .await;

    // Edit.
    let r = w
        .expect(
            201,
            "PATCH",
            "/repos/{owner}/{repo}/pulls/{index}",
            &one,
            "",
            Some(json!({"title": "Add the feature (v2)", "assignees": ["alice"]})),
            a,
        )
        .await;
    assert_eq!(body(&r)["title"], "Add the feature (v2)");
    assert_eq!(body(&r)["assignees"][0]["login"], "alice");

    // Reviews: Bob reviews with a line comment; Alice asks for a review and dismisses.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/pulls/{index}/requested_reviewers",
            &one,
            "",
            Some(json!({"reviewers": ["bob"]})),
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["user"]["login"], "bob");
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/pulls/{index}/reviews",
            &one,
            "",
            Some(json!({"event": "REQUEST_CHANGES", "body": "one thing",
                "comments": [{"path": "feature.txt", "body": "why two?", "new_position": 2}]})),
            b,
        )
        .await;
    let review = body(&r);
    assert_eq!(review["state"], "REQUEST_CHANGES");
    assert_eq!(review["user"]["login"], "bob");
    let review_id = review["id"].as_i64().unwrap().to_string();
    let rv = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", index.as_str()),
        ("id", review_id.as_str()),
    ];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls/{index}/reviews",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}",
        &rv,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/comments",
            &rv,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["body"], "why two?");
    assert_eq!(body(&r)[0]["path"], "feature.txt");
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/dismissals",
            &rv,
            "",
            Some(json!({"message": "addressed"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["dismissed"], true);
    // A pending review is built in two steps and can be deleted.
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/pulls/{index}/reviews",
            &one,
            "",
            Some(json!({"body": "later"})),
            b,
        )
        .await;
    assert_eq!(body(&r)["state"], "PENDING");
    let pending_id = body(&r)["id"].as_i64().unwrap().to_string();
    let pending = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", index.as_str()),
        ("id", pending_id.as_str()),
    ];
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}",
            &pending,
            "",
            Some(json!({"event": "APPROVED", "body": "fine now"})),
            b,
        )
        .await;
    assert_eq!(body(&r)["state"], "APPROVED");
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/pulls/{index}/requested_reviewers",
        &one,
        "",
        Some(json!({"reviewers": ["bob"]})),
        a,
    )
    .await;
    // Reviews of a finished kind cannot be deleted; a fresh pending one can.
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/reviews",
        &one,
        "",
        Some(json!({"event": "PENDING"})),
        b,
    )
    .await;
    let r = w
        .send(
            "GET",
            "/repos/{owner}/{repo}/pulls/{index}/reviews",
            &one,
            "",
            None,
            b,
        )
        .await;
    let pending_review = body(&r)
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["state"] == "PENDING")
        .map(|r| r["id"].as_i64().unwrap().to_string())
        .expect("a pending review of bob");
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}",
        &[
            ("owner", "alice"),
            ("repo", "demo"),
            ("index", index.as_str()),
            ("id", pending_review.as_str()),
        ],
        "",
        None,
        b,
    )
    .await;

    // The base moves on: update the branch, then merge.
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/contents/{filepath}",
        &[("owner", "alice"), ("repo", "demo"), ("filepath", "later.txt")],
        "",
        Some(json!({"content": b64("later\n"), "message": "Move main on", "branch": "main"})),
        a,
    )
    .await;
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/update",
        &one,
        "style=merge",
        None,
        a,
    )
    .await;
    // Bob has no write access: not allowed.
    let r = w
        .send(
            "POST",
            "/repos/{owner}/{repo}/pulls/{index}/merge",
            &one,
            "",
            Some(&json!({"Do": "merge"})),
            b,
        )
        .await;
    assert!(r.status() == 403 || r.status() == 404, "{}", r.status());
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/merge",
        &one,
        "",
        Some(
            json!({"Do": "merge", "MergeTitleField": "Merge the feature", "delete_branch_after_merge": true}),
        ),
        a,
    )
    .await;
    w.expect(
        204,
        "GET",
        "/repos/{owner}/{repo}/pulls/{index}/merge",
        &one,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls/{index}",
            &one,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["merged"], true);
    assert_eq!(body(&r)["state"], "closed");
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/pulls",
            &demo,
            "state=closed",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
}
