//! The framework of the API (E09.1): the forms of authentication, scope enforcement, the error format,
//! pagination headers and the OpenAPI document.

mod support;

use serde_json::{Value, json};
use support::{Auth, PASSWORD, World, body};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_form_of_authentication_names_the_user() {
    let w = World::start().await;
    let user = |r: &cove_test::TestResponse| body(r)["login"].as_str().map(str::to_owned);
    for auth in [
        Auth::Token(&w.alice),
        Auth::Bearer(&w.alice),
        Auth::Basic("alice", PASSWORD),
        // The token as the password, with any user name (what git clients send).
        Auth::Basic("x-access-token", &w.alice),
        Auth::Basic("alice", &w.alice),
    ] {
        let r = w.send("GET", "/user", &[], "", None, auth).await;
        assert_eq!(r.status(), 200, "{auth:?}: {}", r.text());
        assert_eq!(user(&r).as_deref(), Some("alice"), "{auth:?}");
    }
    // The query forms.
    for query in [format!("access_token={}", w.alice), format!("token={}", w.alice)] {
        let r = w.send("GET", "/user", &[], &query, None, Auth::None).await;
        assert_eq!(r.status(), 200, "{query}");
    }
    // Wrong credentials are refused, not treated as anonymous.
    for auth in [
        Auth::Token("cove_nonsense"),
        Auth::Bearer("cove_nonsense"),
        Auth::Basic("alice", "wrong password"),
        Auth::Basic("nobody", PASSWORD),
    ] {
        let r = w.send("GET", "/user", &[], "", None, auth).await;
        assert_eq!(r.status(), 401, "{auth:?}");
        assert!(body(&r)["message"].is_string());
    }
    // Anonymous: public operations work, others ask for credentials.
    assert_eq!(
        w.send("GET", "/version", &[], "", None, Auth::None)
            .await
            .status(),
        200
    );
    assert_eq!(
        w.send("GET", "/user", &[], "", None, Auth::None).await.status(),
        401
    );
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_needs_its_csrf_token_to_change_things() {
    let w = World::start().await;
    let client = w.server.client();
    client
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "alice"), ("password", PASSWORD), ("redirect_to", "/")],
        )
        .await
        .assert_status(303);
    let api = |path: &str| client.url(&format!("/api/v1{path}"));
    // Reading needs no token.
    let r = client.send(client.reqwest().get(api("/user"))).await;
    assert_eq!(r.status(), 200);
    assert_eq!(body(&r)["login"], "alice");
    // Writing without it is refused, with it works.
    let create = json!({"name": "viasession"});
    let r = client
        .send(client.reqwest().post(api("/user/repos")).json(&create))
        .await;
    assert_eq!(r.status(), 403, "{}", r.text());
    let token = client.csrf_token("/").await;
    let r = client
        .send(
            client
                .reqwest()
                .post(api("/user/repos"))
                .header("x-csrf-token", &token)
                .json(&create),
        )
        .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    // A request the browser marks as coming from another site is refused even with the token.
    let r = client
        .send(
            client
                .reqwest()
                .post(api("/user/repos"))
                .header("x-csrf-token", &token)
                .header("sec-fetch-site", "cross-site")
                .json(&json!({"name": "crosssite"})),
        )
        .await;
    assert_eq!(r.status(), 403);
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scopes_limit_what_a_token_may_do() {
    let w = World::start().await;
    let read = Auth::Token(&w.alice_read);
    // Reading repositories is allowed.
    assert_eq!(
        w.send("GET", "/repos/search", &[], "", None, read).await.status(),
        200
    );
    // Writing and reading the user are not.
    let r = w
        .send("POST", "/user/repos", &[], "", Some(&json!({"name": "x"})), read)
        .await;
    assert_eq!(r.status(), 403, "{}", r.text());
    assert!(body(&r)["message"].is_string());
    assert_eq!(w.send("GET", "/user", &[], "", None, read).await.status(), 403);
    // A token of another user cannot act for alice.
    let r = w
        .send(
            "GET",
            "/users/{username}/tokens",
            &[("username", "alice")],
            "",
            None,
            Auth::Token(&w.bob),
        )
        .await;
    assert!(matches!(r.status(), 403 | 404), "{}", r.status());
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn errors_use_the_gitea_format() {
    let w = World::start().await;
    let a = Auth::Token(&w.alice);
    let r = w.send("GET", "/nothing/here", &[], "", None, a).await;
    assert_eq!(r.status(), 404);
    assert!(r.header("content-type").unwrap().starts_with("application/json"));
    let error = body(&r);
    assert_eq!(error.as_object().unwrap().len(), 2);
    assert!(error["url"].as_str().unwrap().ends_with("/api/swagger"));
    // Unprocessable input names the field.
    let r = w
        .send(
            "POST",
            "/user/repos",
            &[],
            "",
            Some(&json!({"name": "bad name!"})),
            a,
        )
        .await;
    assert_eq!(r.status(), 422, "{}", r.text());
    assert!(body(&r)["message"].as_str().unwrap().contains("name"));
    // Broken JSON.
    let r = w
        .client
        .send(
            w.client
                .reqwest()
                .post(w.client.url("/api/v1/user/repos"))
                .header("authorization", format!("token {}", w.alice))
                .header("content-type", "application/json")
                .body("{not json"),
        )
        .await;
    assert_eq!(r.status(), 400);
    assert!(body(&r)["message"].is_string());
    // A method the route lacks.
    let r = w.send("DELETE", "/version", &[], "", None, a).await;
    assert_eq!(r.status(), 405);
    assert!(body(&r)["message"].is_string());
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lists_are_paged_with_link_and_total_headers() {
    let w = World::start().await;
    let a = Auth::Token(&w.alice);
    for n in 0..7 {
        let r = w
            .send(
                "POST",
                "/user/repos",
                &[],
                "",
                Some(&json!({"name": format!("r{n}")})),
                a,
            )
            .await;
        assert_eq!(r.status(), 201, "{}", r.text());
    }
    let names = |r: &cove_test::TestResponse| -> Vec<String> {
        body(r)
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let first = w.send("GET", "/user/repos", &[], "page=1&limit=3", None, a).await;
    assert_eq!(first.header("x-total-count"), Some("7"));
    let link = first.header("link").unwrap();
    assert!(
        link.contains("rel=\"next\"") && link.contains("rel=\"last\""),
        "{link}"
    );
    assert!(!link.contains("rel=\"prev\""), "{link}");
    assert!(link.contains("page=3"), "{link}");
    assert!(
        first
            .header("access-control-expose-headers")
            .unwrap()
            .contains("Link")
    );
    let second = w.send("GET", "/user/repos", &[], "page=2&limit=3", None, a).await;
    let third = w.send("GET", "/user/repos", &[], "page=3&limit=3", None, a).await;
    let beyond = w.send("GET", "/user/repos", &[], "page=4&limit=3", None, a).await;
    assert!(second.header("link").unwrap().contains("rel=\"prev\""));
    assert!(!third.header("link").unwrap().contains("rel=\"next\""));
    assert_eq!(names(&beyond).len(), 0);
    let mut all = names(&first);
    all.extend(names(&second));
    all.extend(names(&third));
    assert_eq!(all.len(), 7);
    let unique: std::collections::BTreeSet<_> = all.iter().collect();
    assert_eq!(unique.len(), 7, "no repeats across pages: {all:?}");
    // The limit is capped at the instance's maximum, and the default is 30.
    let r = w.send("GET", "/user/repos", &[], "limit=1000", None, a).await;
    assert_eq!(names(&r).len(), 7);
    let settings = body(&w.send("GET", "/settings/api", &[], "", None, Auth::None).await);
    assert_eq!(settings["default_paging_num"], 30);
    assert_eq!(settings["max_response_items"], 50);
    w.server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_description_and_viewer_are_served() {
    let w = World::start().await;
    let r = w.send("GET", "/swagger.json", &[], "", None, Auth::None).await;
    let _ = r;
    let r = w.client.get("/swagger.v1.json").await;
    assert_eq!(r.status(), 200);
    let doc: Value = body(&r);
    assert_eq!(doc["swagger"], "2.0");
    assert_eq!(doc["info"]["version"], "1.24.5");
    let paths = doc["paths"].as_object().unwrap();
    assert!(
        paths.contains_key("/repos/{owner}/{repo}")
            && !paths.contains_key("/repos/{owner}/{repo}/pulls/pinned")
    );
    assert_eq!(
        paths.len(),
        cove_api::operations()
            .iter()
            .map(|o| &o.path)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );
    let same = w.client.get("/api/v1/swagger.json").await;
    assert_eq!(same.status(), 200);
    let page = w.client.get("/api/swagger").await;
    assert_eq!(page.status(), 200);
    assert!(page.header("content-type").unwrap().starts_with("text/html"));
    assert!(page.text().contains("/repos/{owner}/{repo}"));
    w.server.shutdown().await;
}
