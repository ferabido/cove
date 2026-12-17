//! The repository half of the remaining operations (E09.16): people around a repository, comments by id,
//! tag protections, git objects by name, comparisons, patches, the avatar, teams, tracked time, transfers
//! and templates.

use cove_test::contract::Case;
use serde_json::json;

use crate::b64;
use crate::support::{Auth, World, body};

/// A 1x1 PNG.
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// A request outside the contract check (setup).
async fn send(
    w: &mut World,
    method: &str,
    template: &str,
    vars: &[(&str, &str)],
    query: &str,
    body: Option<serde_json::Value>,
    auth: Auth<'_>,
) -> cove_test::TestResponse {
    w.send(method, template, vars, query, body.as_ref(), auth).await
}

/// A text body: the description's schema is a string, which the check takes as a download.
fn file() -> Case {
    Case {
        schema: Some(json!({"type": "file"})),
        ..Case::default()
    }
}

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let root = w.root.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let rt = Auth::Token(&root);
    let none = Auth::None;
    let repo = [("owner", "alice"), ("repo", "surface")];

    let r = send(
        w,
        "POST",
        "/user/repos",
        &[],
        "",
        Some(json!({"name": "surface", "private": false, "auto_init": true, "license": "MIT"})),
        a,
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    for (path, text) in [
        (
            ".editorconfig",
            "root = true\n\n[*.txt]\nindent_style = tab\nindent_size = 4\n",
        ),
        ("notes.txt", "one\ntwo\n"),
    ] {
        let r = send(
            w,
            "POST",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &[("owner", "alice"), ("repo", "surface"), ("filepath", path)],
            "",
            Some(json!({"content": b64(text), "message": format!("Add {path}")})),
            a,
        )
        .await;
        assert_eq!(r.status(), 201, "{}", r.text());
    }
    let r = send(w, "GET", "/repos/{owner}/{repo}/commits", &repo, "", None, a).await;
    let commits = body(&r);
    let tip = commits[0]["sha"].as_str().unwrap().to_owned();
    let first = commits.as_array().unwrap().last().unwrap()["sha"]
        .as_str()
        .unwrap()
        .to_owned();

    // People: assignees, reviewers, subscribers.
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/assignees", &repo, "", None, a)
        .await;
    assert!(body(&r).as_array().unwrap().iter().any(|u| u["login"] == "alice"));
    assert!(!body(&r).as_array().unwrap().iter().any(|u| u["login"] == "bob"));
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/assignees",
        &[("owner", "alice"), ("repo", "nope")],
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/reviewers", &repo, "", None, a)
        .await;
    assert!(body(&r).as_array().unwrap().iter().any(|u| u["login"] == "alice"));
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/subscribers",
        &repo,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        200,
        "PUT",
        "/repos/{owner}/{repo}/subscription",
        &repo,
        "",
        None,
        b,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/subscribers",
            &repo,
            "",
            None,
            a,
        )
        .await;
    assert!(
        body(&r).as_array().unwrap().iter().any(|u| u["login"] == "bob"),
        "{}",
        r.text()
    );

    // Avatar.
    w.expect(
        204,
        "POST",
        "/repos/{owner}/{repo}/avatar",
        &repo,
        "",
        Some(json!({"image": PNG})),
        a,
    )
    .await;
    w.expect(
        400,
        "POST",
        "/repos/{owner}/{repo}/avatar",
        &repo,
        "",
        Some(json!({"image": "not base64!"})),
        a,
    )
    .await;
    w.expect(
        403,
        "POST",
        "/repos/{owner}/{repo}/avatar",
        &repo,
        "",
        Some(json!({"image": PNG})),
        b,
    )
    .await;
    let r = send(w, "GET", "/repos/{owner}/{repo}", &repo, "", None, a).await;
    assert!(
        body(&r)["avatar_url"]
            .as_str()
            .unwrap()
            .contains("/-/repo-avatar/alice/surface"),
        "{}",
        r.text()
    );
    w.expect(204, "DELETE", "/repos/{owner}/{repo}/avatar", &repo, "", None, a)
        .await;

    // Issues: comments by id, subscriptions, deleting.
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/issues",
        &repo,
        "",
        Some(json!({"title": "surface issue", "body": "text"})),
        a,
    )
    .await;
    let number = body(&r)["number"].as_i64().unwrap().to_string();
    let issue = [
        ("owner", "alice"),
        ("repo", "surface"),
        ("index", number.as_str()),
    ];
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/comments",
        &issue,
        "",
        Some(json!({"body": "first comment"})),
        a,
    )
    .await;
    let comment = body(&r)["id"].as_i64().unwrap().to_string();
    let cvars = [("owner", "alice"), ("repo", "surface"), ("id", comment.as_str())];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/comments",
            &repo,
            "",
            None,
            a,
        )
        .await;
    assert!(
        body(&r)
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["body"] == "first comment")
    );
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/comments",
        &repo,
        "since=2999-01-01T00:00:00Z",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issues/comments/{id}",
            &cvars,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["body"], "first comment");
    assert_eq!(body(&r)["user"]["login"], "alice");
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/issues/comments/{id}",
        &[("owner", "alice"), ("repo", "surface"), ("id", "99999")],
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/issues/comments/{id}",
            &cvars,
            "",
            Some(json!({"body": "edited comment"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["body"], "edited comment");
    w.expect(
        403,
        "PATCH",
        "/repos/{owner}/{repo}/issues/comments/{id}",
        &cvars,
        "",
        Some(json!({"body": "not yours"})),
        b,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/comments/{id}",
        &cvars,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/issues/comments/{id}",
        &cvars,
        "",
        None,
        a,
    )
    .await;

    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/issues/{index}/subscriptions",
        &issue,
        "",
        None,
        a,
    )
    .await;

    // Repository time (needs tracked time on the repository).
    send(
        w,
        "PATCH",
        "/repos/{owner}/{repo}",
        &repo,
        "",
        Some(json!({"has_issues": true, "internal_tracker": {"enable_time_tracker": true}})),
        a,
    )
    .await;
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/issues/{index}/times",
        &issue,
        "",
        Some(json!({"time": 90})),
        a,
    )
    .await;
    assert!(r.status() == 200, "{}", r.text());
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/times", &repo, "", None, a)
        .await;
    assert_eq!(body(&r)[0]["time"], 90, "{}", r.text());
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/times",
            &repo,
            "user=alice",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let alice_times = [("owner", "alice"), ("repo", "surface"), ("user", "alice")];
    w.expect(
        200,
        "GET",
        "/repos/{owner}/{repo}/times/{user}",
        &alice_times,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        403,
        "GET",
        "/repos/{owner}/{repo}/times/{user}",
        &alice_times,
        "",
        None,
        b,
    )
    .await;

    // Delete an issue: administrators only.
    w.expect(
        403,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}",
        &issue,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/issues/{index}",
        &issue,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/issues/{index}",
        &issue,
        "",
        None,
        a,
    )
    .await;

    // Issue configuration.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/issue_config/validate",
            &repo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["valid"], true);

    // Files: several at once, media, the editorconfig, licenses.
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/file-contents",
            &repo,
            "",
            Some(json!({"files": ["notes.txt", ".editorconfig"]})),
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 2);
    assert_eq!(body(&r)[0]["path"], "notes.txt");
    w.expect(
        404,
        "POST",
        "/repos/{owner}/{repo}/file-contents",
        &repo,
        "",
        Some(json!({"files": ["missing.txt"]})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/file-contents",
            &repo,
            "body=%7B%22files%22%3A%5B%22notes.txt%22%5D%7D",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)[0]["name"], "notes.txt");
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/file-contents",
        &repo,
        "ref=nope&body=%7B%22files%22%3A%5B%22notes.txt%22%5D%7D",
        None,
        a,
    )
    .await;
    let notes = [("owner", "alice"), ("repo", "surface"), ("filepath", "notes.txt")];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/media/{filepath}",
            &notes,
            "",
            None,
            a,
            Case::default(),
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.text(), "one\ntwo\n");
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/media/{filepath}",
            &[("owner", "alice"), ("repo", "surface"), ("filepath", "gone.txt")],
            "",
            None,
            a,
            Case::default(),
        )
        .await;
    assert_eq!(r.status(), 404);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/editorconfig/{filepath}",
            &notes,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["indent_style"], "tab");
    assert_eq!(body(&r)["indent_size"], "4");
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/editorconfig/{filepath}",
        &[("owner", "alice"), ("repo", "surface"), ("filepath", "main.rs")],
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/licenses", &repo, "", None, a)
        .await;
    assert_eq!(body(&r), json!(["MIT"]));

    // Git objects.
    let one = [("owner", "alice"), ("repo", "surface"), ("sha", tip.as_str())];
    let r = w
        .call(
            "GET",
            "/repos/{owner}/{repo}/git/commits/{sha}.{diffType}",
            &[
                ("owner", "alice"),
                ("repo", "surface"),
                ("sha", &tip),
                ("diffType", "diff"),
            ],
            "",
            None,
            a,
            file(),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    assert!(r.text().contains("+two"), "{}", r.text());
    w.call(
        "GET",
        "/repos/{owner}/{repo}/git/commits/{sha}.{diffType}",
        &[
            ("owner", "alice"),
            ("repo", "surface"),
            ("sha", "0000000000000000000000000000000000000000"),
            ("diffType", "patch"),
        ],
        "",
        None,
        a,
        Case::default(),
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/contents/{filepath}",
            &notes,
            "",
            None,
            a,
        )
        .await;
    let blob = body(&r)["sha"].as_str().unwrap().to_owned();
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/git/blobs/{sha}",
            &[("owner", "alice"), ("repo", "surface"), ("sha", blob.as_str())],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["encoding"], "base64");
    assert_eq!(body(&r)["content"], b64("one\ntwo\n"));
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/git/blobs/{sha}",
        &[
            ("owner", "alice"),
            ("repo", "surface"),
            ("sha", "0123456789012345678901234567890123456789"),
        ],
        "",
        None,
        a,
    )
    .await;
    // No notes yet: 404.
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/git/notes/{sha}",
        &one,
        "",
        None,
        a,
    )
    .await;
    // An annotated tag.
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/tags",
        &repo,
        "",
        Some(json!({"tag_name": "v0.1", "target": "main", "message": "first release"})),
        a,
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let tag_object = body(&r)["id"].as_str().unwrap().to_owned();
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/git/tags/{sha}",
            &[
                ("owner", "alice"),
                ("repo", "surface"),
                ("sha", tag_object.as_str()),
            ],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["tag"], "v0.1");
    assert_eq!(
        body(&r)["message"],
        "first release\n".trim_end_matches('\n').to_owned() + "\n"
    );
    assert_eq!(body(&r)["object"]["sha"], tip.as_str());
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/git/tags/{sha}",
        &one,
        "",
        None,
        a,
    )
    .await;

    // Compare.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/compare/{basehead}",
            &[
                ("owner", "alice"),
                ("repo", "surface"),
                ("basehead", &format!("{first}...main")),
            ],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["total_commits"], 2, "{}", r.text());
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/compare/{basehead}",
        &[
            ("owner", "alice"),
            ("repo", "surface"),
            ("basehead", "main...nope"),
        ],
        "",
        None,
        a,
    )
    .await;

    // A diff applied as a patch, to a new branch.
    let patch = "diff --git a/notes.txt b/notes.txt\n--- a/notes.txt\n+++ b/notes.txt\n@@ -1,2 +1,3 @@\n one\n two\n+three\n";
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/diffpatch",
            &repo,
            "",
            Some(json!({"content": patch, "message": "Add three", "new_branch": "patched", "sha": tip})),
            a,
        )
        .await;
    assert_eq!(
        body(&r)["commit"]["message"],
        "Add three\n".trim_end().to_owned() + "\n"
    );
    w.expect(
        422,
        "POST",
        "/repos/{owner}/{repo}/diffpatch",
        &repo,
        "",
        Some(json!({"content": patch, "message": "Again", "branch": "patched", "sha": tip})),
        a,
    )
    .await;
    w.expect(
        403,
        "POST",
        "/repos/{owner}/{repo}/diffpatch",
        &repo,
        "",
        Some(json!({"content": patch, "message": "Not allowed", "sha": tip})),
        b,
    )
    .await;

    // Rename a branch.
    let patched = [("owner", "alice"), ("repo", "surface"), ("branch", "patched")];
    w.expect(
        204,
        "PATCH",
        "/repos/{owner}/{repo}/branches/{branch}",
        &patched,
        "",
        Some(json!({"name": "patched-three"})),
        a,
    )
    .await;
    w.expect(
        404,
        "PATCH",
        "/repos/{owner}/{repo}/branches/{branch}",
        &patched,
        "",
        Some(json!({"name": "again"})),
        a,
    )
    .await;

    // A pull request: the commit of its merge, an undismissed review, a cancelled auto merge.
    send(
        w,
        "POST",
        "/repos/{owner}/{repo}/contents/{filepath}",
        &[("owner", "alice"), ("repo", "surface"), ("filepath", "feature.txt")],
        "",
        Some(json!({"content": b64("f\n"), "message": "Add feature", "branch": "main", "new_branch": "feature"})),
        a,
    )
    .await;
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/pulls",
        &repo,
        "",
        Some(json!({"title": "Feature", "head": "feature", "base": "main"})),
        a,
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let pull = body(&r)["number"].as_i64().unwrap().to_string();
    let pvars = [("owner", "alice"), ("repo", "surface"), ("index", pull.as_str())];
    w.expect(
        404,
        "DELETE",
        "/repos/{owner}/{repo}/pulls/{index}/merge",
        &pvars,
        "",
        None,
        a,
    )
    .await;
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/reviews",
        &pvars,
        "",
        Some(json!({"event": "REQUEST_CHANGES", "body": "needs work"})),
        b,
    )
    .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let review = body(&r)["id"].as_i64().unwrap().to_string();
    let rvars = [
        ("owner", "alice"),
        ("repo", "surface"),
        ("index", pull.as_str()),
        ("id", review.as_str()),
    ];
    w.expect(
        409,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/undismissals",
        &rvars,
        "",
        None,
        a,
    )
    .await;
    send(
        w,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/dismissals",
        &rvars,
        "",
        Some(json!({"message": "stale"})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/undismissals",
            &rvars,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["dismissed"], false);
    w.expect(
        403,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/reviews/{id}/undismissals",
        &rvars,
        "",
        None,
        b,
    )
    .await;
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/pulls/{index}/merge",
        &pvars,
        "",
        Some(json!({"Do": "merge"})),
        a,
    )
    .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let r = send(
        w,
        "GET",
        "/repos/{owner}/{repo}/commits",
        &repo,
        "limit=1",
        None,
        a,
    )
    .await;
    let merged = body(&r)[0]["sha"].as_str().unwrap().to_owned();
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/commits/{sha}/pull",
            &[("owner", "alice"), ("repo", "surface"), ("sha", merged.as_str())],
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["number"].as_i64().unwrap().to_string(), pull);
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/commits/{sha}/pull",
        &[("owner", "alice"), ("repo", "surface"), ("sha", first.as_str())],
        "",
        None,
        a,
    )
    .await;

    // Tag protections.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/tag_protections",
            &repo,
            "",
            Some(json!({"name_pattern": "v*", "whitelist_usernames": ["alice"]})),
            a,
        )
        .await;
    assert_eq!(body(&r)["name_pattern"], "v*");
    let id = body(&r)["id"].as_i64().unwrap().to_string();
    let tp = [("owner", "alice"), ("repo", "surface"), ("id", id.as_str())];
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/tag_protections",
            &repo,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/tag_protections/{id}",
            &tp,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["whitelist_usernames"], json!(["alice"]));
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/tag_protections/{id}",
            &tp,
            "",
            Some(json!({"name_pattern": "release-*"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["name_pattern"], "release-*");
    assert_eq!(body(&r)["whitelist_usernames"], json!(["alice"]));
    w.expect(
        403,
        "POST",
        "/repos/{owner}/{repo}/tag_protections",
        &repo,
        "",
        Some(json!({"name_pattern": "x*"})),
        b,
    )
    .await;
    w.expect(
        422,
        "POST",
        "/repos/{owner}/{repo}/tag_protections",
        &repo,
        "",
        Some(json!({})),
        a,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/tag_protections/{id}",
        &tp,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/tag_protections/{id}",
        &tp,
        "",
        None,
        a,
    )
    .await;

    // Teams of an organization's repository; a user's repository answers 405.
    w.expect(405, "GET", "/repos/{owner}/{repo}/teams", &repo, "", None, a)
        .await;
    send(w, "POST", "/orgs", &[], "", Some(json!({"username": "labs"})), a).await;
    let r = send(
        w,
        "POST",
        "/orgs/{org}/repos",
        &[("org", "labs")],
        "",
        Some(json!({"name": "lib"})),
        a,
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    send(
        w,
        "POST",
        "/orgs/{org}/teams",
        &[("org", "labs")],
        "",
        Some(json!({"name": "crew", "permission": "write", "units": ["repo.code"]})),
        a,
    )
    .await;
    let lib = [("owner", "labs"), ("repo", "lib")];
    let crew = [("owner", "labs"), ("repo", "lib"), ("team", "crew")];
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/teams", &lib, "", None, a)
        .await;
    let names: Vec<_> = body(&r)
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["Owners"], "{names:?}");
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/teams/{team}",
        &crew,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/teams/{team}",
        &crew,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        204,
        "PUT",
        "/repos/{owner}/{repo}/teams/{team}",
        &crew,
        "",
        None,
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/teams/{team}",
            &crew,
            "",
            None,
            a,
        )
        .await;
    assert_eq!(body(&r)["name"], "crew");
    w.expect(
        404,
        "PUT",
        "/repos/{owner}/{repo}/teams/{team}",
        &crew,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/teams/{team}",
        &crew,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "DELETE",
        "/repos/{owner}/{repo}/teams/{team}",
        &crew,
        "",
        None,
        a,
    )
    .await;
    w.expect(
        405,
        "PUT",
        "/repos/{owner}/{repo}/teams/{team}",
        &[("owner", "alice"), ("repo", "surface"), ("team", "crew")],
        "",
        None,
        a,
    )
    .await;
    w.expect(
        405,
        "GET",
        "/repos/{owner}/{repo}/teams/{team}",
        &[("owner", "alice"), ("repo", "surface"), ("team", "crew")],
        "",
        None,
        a,
    )
    .await;
    w.expect(
        405,
        "DELETE",
        "/repos/{owner}/{repo}/teams/{team}",
        &[("owner", "alice"), ("repo", "surface"), ("team", "crew")],
        "",
        None,
        a,
    )
    .await;

    // Merge upstream: Bob's fork follows Alice's repository.
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/forks",
        &repo,
        "",
        Some(json!({})),
        b,
    )
    .await;
    assert_eq!(r.status(), 202, "{}", r.text());
    let fork = [("owner", "bob"), ("repo", "surface")];
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/merge-upstream",
            &fork,
            "",
            Some(json!({"branch": "main"})),
            b,
        )
        .await;
    assert_eq!(body(&r)["merge_type"], "none");
    send(
        w,
        "POST",
        "/repos/{owner}/{repo}/contents/{filepath}",
        &[("owner", "alice"), ("repo", "surface"), ("filepath", "later.txt")],
        "",
        Some(json!({"content": b64("later\n"), "message": "Later"})),
        a,
    )
    .await;
    let r = w
        .expect(
            200,
            "POST",
            "/repos/{owner}/{repo}/merge-upstream",
            &fork,
            "",
            Some(json!({"branch": "main"})),
            b,
        )
        .await;
    assert_eq!(body(&r)["merge_type"], "fast-forward");
    w.expect(
        400,
        "POST",
        "/repos/{owner}/{repo}/merge-upstream",
        &repo,
        "",
        Some(json!({"branch": "main"})),
        a,
    )
    .await;

    // Templates: a repository from a template.
    send(
        w,
        "PATCH",
        "/repos/{owner}/{repo}",
        &repo,
        "",
        Some(json!({"template": true})),
        a,
    )
    .await;
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{template_owner}/{template_repo}/generate",
            &[("template_owner", "alice"), ("template_repo", "surface")],
            "",
            Some(json!({"owner": "alice", "name": "from-template", "private": false, "git_content": true, "description": "generated"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["full_name"], "alice/from-template");
    assert_eq!(body(&r)["description"], "generated");
    let r = send(
        w,
        "GET",
        "/repos/{owner}/{repo}/contents/{filepath}",
        &[
            ("owner", "alice"),
            ("repo", "from-template"),
            ("filepath", "notes.txt"),
        ],
        "",
        None,
        a,
    )
    .await;
    assert_eq!(r.status(), 200);
    w.expect(
        409,
        "POST",
        "/repos/{template_owner}/{template_repo}/generate",
        &[("template_owner", "alice"), ("template_repo", "surface")],
        "",
        Some(json!({"owner": "alice", "name": "from-template"})),
        a,
    )
    .await;
    w.expect(
        404,
        "POST",
        "/repos/{template_owner}/{template_repo}/generate",
        &[("template_owner", "alice"), ("template_repo", "nope")],
        "",
        Some(json!({"owner": "alice", "name": "x"})),
        a,
    )
    .await;

    // Transfers: to a user who has to accept, then the other way.
    let generated = [("owner", "alice"), ("repo", "from-template")];
    let r = w
        .expect(
            202,
            "POST",
            "/repos/{owner}/{repo}/transfer",
            &generated,
            "",
            Some(json!({"new_owner": "bob"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["full_name"], "alice/from-template", "{}", r.text());
    w.expect(
        200,
        "POST",
        "/repos/{owner}/{repo}/transfer/reject",
        &generated,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        404,
        "POST",
        "/repos/{owner}/{repo}/transfer/reject",
        &generated,
        "",
        None,
        b,
    )
    .await;
    w.expect(
        202,
        "POST",
        "/repos/{owner}/{repo}/transfer",
        &generated,
        "",
        Some(json!({"new_owner": "bob"})),
        a,
    )
    .await;
    let r = w
        .expect(
            202,
            "POST",
            "/repos/{owner}/{repo}/transfer/accept",
            &generated,
            "",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r)["full_name"], "bob/from-template", "{}", r.text());
    let r = send(
        w,
        "POST",
        "/repos/{owner}/{repo}/transfer",
        &[("owner", "bob"), ("repo", "from-template")],
        "",
        Some(json!({})),
        b,
    )
    .await;
    assert_eq!(r.status(), 422, "{}", r.text());
    // Cleanup of what later modules do not expect.
    for (owner, name, auth) in [
        ("bob", "from-template", b),
        ("bob", "surface", b),
        ("alice", "surface", a),
        ("labs", "lib", a),
    ] {
        let _ = rt;
        send(
            w,
            "DELETE",
            "/repos/{owner}/{repo}",
            &[("owner", owner), ("repo", name)],
            "",
            None,
            auth,
        )
        .await;
    }
}
