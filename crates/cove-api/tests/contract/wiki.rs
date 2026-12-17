//! The wiki of a repository (E17.4).

use serde_json::json;

use crate::b64;
use crate::support::{Auth, World, body};

pub async fn run(w: &mut World) {
    let alice = w.alice.clone();
    let bob = w.bob.clone();
    let a = Auth::Token(&alice);
    let b = Auth::Token(&bob);
    let demo = [("owner", "alice"), ("repo", "demo")];
    let page = |name: &'static str| [("owner", "alice"), ("repo", "demo"), ("pageName", name)];

    // A wiki nobody wrote to has no pages.
    let r = w
        .expect(200, "GET", "/repos/{owner}/{repo}/wiki/pages", &demo, "", None, b)
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 0);
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/wiki/page/{pageName}",
        &page("Home"),
        "",
        None,
        b,
    )
    .await;

    // Create pages; a stranger cannot; an existing page and a bad body are 400.
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/wiki/new",
            &demo,
            "",
            Some(json!({"title": "Home", "content_base64": b64("# Home\n"), "message": "first"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["title"], "Home");
    assert_eq!(body(&r)["content_base64"], b64("# Home\n"));
    assert_eq!(body(&r)["commit_count"], 1);
    assert_eq!(
        body(&r)["last_commit"]["message"].as_str().unwrap().trim(),
        "first"
    );
    w.expect(
        403,
        "POST",
        "/repos/{owner}/{repo}/wiki/new",
        &demo,
        "",
        Some(json!({"title": "Other", "content_base64": b64("x")})),
        b,
    )
    .await;
    w.expect(
        400,
        "POST",
        "/repos/{owner}/{repo}/wiki/new",
        &demo,
        "",
        Some(json!({"title": "Home", "content_base64": b64("again")})),
        a,
    )
    .await;
    w.expect(
        400,
        "POST",
        "/repos/{owner}/{repo}/wiki/new",
        &demo,
        "",
        Some(json!({"title": "Broken", "content_base64": "***"})),
        a,
    )
    .await;
    let r = w
        .expect(
            201,
            "POST",
            "/repos/{owner}/{repo}/wiki/new",
            &demo,
            "",
            Some(json!({"title": "Install notes", "content_base64": b64("steps\n")})),
            a,
        )
        .await;
    assert_eq!(body(&r)["sub_url"], "Install-notes");
    w.expect(
        201,
        "POST",
        "/repos/{owner}/{repo}/wiki/new",
        &demo,
        "",
        Some(json!({"title": "_Sidebar", "content_base64": b64("[[Home]]\n")})),
        a,
    )
    .await;

    // Read: the list is paged, the page carries text, sidebar and footer.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/wiki/pages",
            &demo,
            "limit=1",
            None,
            b,
        )
        .await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    assert!(r.header("link").unwrap().contains("rel=\"next\""));
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/wiki/page/{pageName}",
            &page("Install notes"),
            "",
            None,
            Auth::None,
        )
        .await;
    assert_eq!(body(&r)["content_base64"], b64("steps\n"));
    assert_eq!(body(&r)["sidebar"], "[[Home]]\n");
    assert!(
        body(&r)["html_url"]
            .as_str()
            .unwrap()
            .ends_with("/alice/demo/wiki/Install-notes")
    );

    // Edit: the text, and a new title renames the page.
    w.expect(
        403,
        "PATCH",
        "/repos/{owner}/{repo}/wiki/page/{pageName}",
        &page("Home"),
        "",
        Some(json!({"content_base64": b64("hacked")})),
        b,
    )
    .await;
    let r = w
        .expect(
            200,
            "PATCH",
            "/repos/{owner}/{repo}/wiki/page/{pageName}",
            &page("Home"),
            "",
            Some(json!({"title": "Start", "content_base64": b64("# Start\n"), "message": "rename"})),
            a,
        )
        .await;
    assert_eq!(body(&r)["title"], "Start");
    assert_eq!(body(&r)["content_base64"], b64("# Start\n"));
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/wiki/page/{pageName}",
        &page("Home"),
        "",
        None,
        a,
    )
    .await;

    // The revisions of the renamed page: the edit and the rename are commits, the creation is followed.
    let r = w
        .expect(
            200,
            "GET",
            "/repos/{owner}/{repo}/wiki/revisions/{pageName}",
            &page("Start"),
            "",
            None,
            b,
        )
        .await;
    assert!(body(&r)["commits"].as_array().unwrap().len() >= 2);
    assert_eq!(
        body(&r)["commits"][0]["message"].as_str().unwrap().trim(),
        "rename"
    );
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/wiki/revisions/{pageName}",
        &page("Nope"),
        "",
        None,
        b,
    )
    .await;

    // Delete.
    w.expect(
        403,
        "DELETE",
        "/repos/{owner}/{repo}/wiki/page/{pageName}",
        &page("Install notes"),
        "",
        None,
        b,
    )
    .await;
    w.expect(
        204,
        "DELETE",
        "/repos/{owner}/{repo}/wiki/page/{pageName}",
        &page("Install notes"),
        "",
        None,
        a,
    )
    .await;
    w.expect(
        404,
        "GET",
        "/repos/{owner}/{repo}/wiki/page/{pageName}",
        &page("Install notes"),
        "",
        None,
        a,
    )
    .await;
}
