//! Releases, assets, archives and the files of issues and comments (E09.11).

use serde_json::json;

use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let demo = [("owner", "alice"), ("repo", "demo")];

    // A draft is invisible to others and makes no tag.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/releases",
            &demo,
            "",
            Some(json!({"tag_name": "v0.1", "name": "Draft", "body": "wip", "draft": true})),
            a,
        )
        .await;
    let draft = body(&r)["id"].as_i64().unwrap().to_string();
    assert_eq!(body(&r)["draft"], true);
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/releases", &demo, "", None, b)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 0);
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/releases/{id}",
        &[("owner", "alice"), ("repo", "demo"), ("id", &draft)],
        "",
        None,
        b,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/releases",
            &demo,
            "draft=true",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);

    // Publish it: the tag is made.
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/releases/{id}",
            &[("owner", "alice"), ("repo", "demo"), ("id", &draft)],
            "",
            Some(json!({"draft": false, "name": "First"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["name"], "First");
    assert!(body(&r)["published_at"].is_string());
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/tags/{tag}",
        &[("owner", "alice"), ("repo", "demo"), ("tag", "v0.1")],
        "",
        None,
        a,
    )
    .await;

    // A second release for the tag, and a write needs the right to write.
    w.expect(
        409,
        "POST",
        "/repos/{owner}/{repo}/releases",
        &demo,
        "",
        Some(json!({"tag_name": "v0.1"})),
        a,
    )
    .await;
    let r = w
        .call(
            "POST",
            "/repos/{owner}/{repo}/releases",
            &demo,
            "",
            Some(json!({"tag_name": "v9"})),
            b,
            cove_test::contract::Case::default(),
        )
        .await;
    assert!(matches!(r.status(), 403 | 404), "{}", r.status());
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/releases",
            &demo,
            "",
            Some(json!({"tag_name": "v0.2-rc", "prerelease": true, "target_commitish": "main"})),
            a,
        )
        .await;
    let rc = body(&r)["id"].as_i64().unwrap().to_string();

    // Latest skips pre-releases; by tag.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/releases/latest",
            &demo,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["tag_name"], "v0.1");
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/releases/tags/{tag}",
        &[("owner", "alice"), ("repo", "demo"), ("tag", "v0.2-rc")],
        "",
        None,
        b,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/releases",
            &demo,
            "pre-release=true",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);

    // Assets.
    let item = [("owner", "alice"), ("repo", "demo"), ("id", &draft)];
    let r = w
        .upload(
            "/repos/{owner}/{repo}/releases/{id}/assets",
            &item,
            "name=notes.txt",
            "x.txt",
            b"hello",
            a,
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let asset = body(&r)["id"].as_i64().unwrap().to_string();
    assert_eq!(body(&r)["name"], "notes.txt");
    assert_eq!(body(&r)["size"], 5);
    let r = w
        .upload(
            "/repos/{owner}/{repo}/releases/{id}/assets",
            &item,
            "name=notes.txt",
            "x.txt",
            b"again",
            a,
        )
        .await;
    assert_eq!(r.status(), 409);
    let one = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("id", &draft),
        ("attachment_id", &asset),
    ];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/releases/{id}/assets",
        &item,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
        &one,
        "",
        None,
        b,
    )
    .await;
    let r = w
        .expect(
            201,
            "PATCH",
            "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
            &one,
            "",
            Some(json!({"name": "README.txt"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["name"], "README.txt");
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/releases/{id}",
            &item,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["assets"][0]["name"], "README.txt");
    assert!(
        body(&r)["assets"][0]["browser_download_url"]
            .as_str()
            .unwrap()
            .ends_with("/alice/demo/releases/download/v0.1/README.txt")
    );

    // Archives.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/archive/{archive}",
            &[("owner", "alice"), ("repo", "demo"), ("archive", "v0.1.zip")],
            "",
            None,
            b,
        )
        .await;
    assert!(r.body().starts_with(b"PK"));
    w.expect(
        400,
        "GET",
        "/repos/{owner}/{repo}/archive/{archive}",
        &[("owner", "alice"), ("repo", "demo"), ("archive", "v0.1.rar")],
        "",
        None,
        b,
    )
    .await;

    // Files of an issue and of a comment.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/issues",
            &demo,
            "",
            Some(json!({"title": "Files"})),
            a,
        )
        .await;
    let index = body(&r)["number"].as_i64().unwrap().to_string();
    let issue = [("owner", "alice"), ("repo", "demo"), ("index", &index)];
    let r = w
        .upload(
            "/repos/{owner}/{repo}/issues/{index}/assets",
            &issue,
            "",
            "log.txt",
            b"boom",
            a,
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let issue_asset = body(&r)["id"].as_i64().unwrap().to_string();
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/{index}/assets",
        &issue,
        "",
        None,
        b,
    )
    .await;
    let issue_one = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("index", &index),
        ("attachment_id", &issue_asset),
    ];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}",
        &issue_one,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        201,
        "PATCH",
        "/repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}",
        &issue_one,
        "",
        Some(json!({"name": "renamed.txt"})),
        a,
    )
    .await;
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/issues/{index}/comments",
            &issue,
            "",
            Some(json!({"body": "see"})),
            a,
        )
        .await;
    let comment = body(&r)["id"].as_i64().unwrap().to_string();
    let c = [("owner", "alice"), ("repo", "demo"), ("id", &comment)];
    let r = w
        .upload(
            "/repos/{owner}/{repo}/issues/comments/{id}/assets",
            &c,
            "",
            "c.txt",
            b"c",
            a,
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let comment_asset = body(&r)["id"].as_i64().unwrap().to_string();
    let c_one = [
        ("owner", "alice"),
        ("repo", "demo"),
        ("id", &comment),
        ("attachment_id", &comment_asset),
    ];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/comments/{id}/assets",
        &c,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}",
        &c_one,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        201,
        "PATCH",
        "/repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}",
        &c_one,
        "",
        Some(json!({"name": "c2.txt"})),
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/comments/{id}/assets/{attachment_id}",
        &c_one,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}/assets/{attachment_id}",
        &issue_one,
        "",
        None,
        a,
    )
    .await;

    // Deleting.
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/releases/{id}/assets/{attachment_id}",
        &one,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/releases/{id}",
        &[("owner", "alice"), ("repo", "demo"), ("id", &rc)],
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/releases/tags/{tag}",
        &[("owner", "alice"), ("repo", "demo"), ("tag", "v0.1")],
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/releases/latest",
        &demo,
        "",
        None,
        a,
    )
    .await;
}
