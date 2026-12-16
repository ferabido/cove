//! E12.5: what an unmodified Woodpecker server does against this instance, replayed in the test process.
//! Woodpecker's Gitea driver is plain OAuth 2.0 (no scope, no PKCE, client credentials in a Basic header
//! or the body) followed by Gitea SDK calls with `Authorization: token`. The containers run in CI
//! (`scripts/woodpecker-e2e.sh`); this test keeps the parts that need no container honest: sign-in,
//! repository activation (hook), reading the pipeline file, reporting the status, refreshing the token.

mod support;

use base64ct::{Base64, Encoding};
use cove_core::oauth::{self, ApplicationOwner, CreateApplication};
use cove_core::{Actor, Ctx};
use serde_json::{Value, json};
use support::{PASSWORD, World, body};

const REDIRECT: &str = "http://127.0.0.1:8000/authorize";
const PIPELINE: &str = "steps:\n  - name: hello\n    image: alpine\n    commands:\n      - echo hello\n";

fn param(location: &str, name: &str) -> Option<String> {
    let query = location.split_once('?').map_or("", |(_, q)| q);
    serde_urlencoded::from_str::<Vec<(String, String)>>(query)
        .unwrap()
        .into_iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v)
}

async fn application(ctx: &Ctx) -> (String, String) {
    let created = oauth::create_application(
        ctx,
        &Actor::System,
        CreateApplication {
            owner: Some(ApplicationOwner::Instance),
            name: "Woodpecker".to_owned(),
            redirect_uris: vec![REDIRECT.to_owned()],
            confidential: true,
        },
    )
    .await
    .expect("register Woodpecker");
    (
        created.application.client_id,
        created.secret.expect("a secret").expose().to_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn woodpecker_signs_in_activates_a_repository_and_reports_a_status() {
    let w = World::start().await;
    let ctx = w.server.services().clone();
    let (client_id, secret) = application(&ctx).await;

    // The user's repository with a pipeline file, made the usual way.
    let api = |method: &str, path: &str, token: &str, payload: Option<Value>| {
        let c = &w.client;
        let mut request = c
            .reqwest()
            .request(method.parse().unwrap(), c.url(&format!("/api/v1{path}")))
            .header("authorization", format!("token {token}"));
        if let Some(payload) = payload {
            request = request.json(&payload);
        }
        c.send(request)
    };
    let r = api(
        "POST",
        "/user/repos",
        &w.alice,
        Some(json!({"name": "ci", "private": false, "auto_init": true, "default_branch": "main"})),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let repo_id = body(&r)["id"].as_i64().unwrap();
    let r = api(
        "POST",
        "/repos/alice/ci/contents/.woodpecker.yaml",
        &w.alice,
        Some(
            json!({"content": Base64::encode_string(PIPELINE.as_bytes()), "message": "Add a pipeline",
            "branch": "main"}),
        ),
    )
    .await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let sha = body(&r)["commit"]["sha"].as_str().unwrap().to_owned();

    // Login: the redirect of `config.AuthCodeURL(state)`, with neither scope nor PKCE.
    let browser = w.server.client();
    browser
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "alice"), ("password", PASSWORD)],
        )
        .await
        .assert_status(303);
    let authorize = format!(
        "/login/oauth/authorize?{}",
        serde_urlencoded::to_string([
            ("client_id", client_id.as_str()),
            ("redirect_uri", REDIRECT),
            ("response_type", "code"),
            ("state", "wp-state"),
        ])
        .unwrap()
    );
    let response = browser.get(&authorize).await;
    response.assert_status(303);
    let consent = response.location().unwrap().to_owned();
    assert!(consent.starts_with("/user/consent?request="), "{consent}");
    let csrf = browser.csrf_token(&consent).await;
    let request = param(&consent, "request").unwrap();
    let done = browser
        .post_form_csrf(
            "/user/consent",
            &csrf,
            &[("request", &request), ("decision", "approve")],
        )
        .await;
    done.assert_status(303);
    let back = done.location().unwrap().to_owned();
    assert!(back.starts_with(REDIRECT), "{back}");
    assert_eq!(param(&back, "state").as_deref(), Some("wp-state"));
    let code = param(&back, "code").expect("a code");

    // `config.Exchange`: the client authenticates with Basic first (golang.org/x/oauth2 auto-detects).
    let basic = Base64::encode_string(format!("{client_id}:{secret}").as_bytes());
    let anonymous = cove_test::TestClient::new(w.server.base_url());
    let r = anonymous
        .send(
            anonymous
                .reqwest()
                .post(anonymous.url("/login/oauth/access_token"))
                .header("authorization", format!("Basic {basic}"))
                .form(&[
                    ("grant_type", "authorization_code"),
                    ("code", code.as_str()),
                    ("redirect_uri", REDIRECT),
                ]),
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let tokens = body(&r);
    assert!(
        tokens["token_type"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case("bearer")
    );
    assert!(tokens["expires_in"].as_i64().unwrap() > 0);
    let access = tokens["access_token"].as_str().unwrap().to_owned();
    let refresh = tokens["refresh_token"]
        .as_str()
        .expect("a refresh token")
        .to_owned();

    // `Login`, `Repos`, `Teams`, `Repo`.
    let r = api("GET", "/version", &access, None).await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let r = api("GET", "/user", &access, None).await;
    assert_eq!(r.status(), 200, "{}", r.text());
    assert_eq!(body(&r)["login"], "alice");
    assert!(body(&r)["id"].as_i64().unwrap() > 0);
    let r = api("GET", "/user/repos?page=1&limit=50", &access, None).await;
    let repos = body(&r);
    assert!(
        repos
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["full_name"] == "alice/ci")
    );
    let r = api("GET", "/user/orgs?page=1&limit=50", &access, None).await;
    assert!(body(&r).as_array().unwrap().iter().any(|o| o["name"] == "acme"));
    let r = api("GET", &format!("/repositories/{repo_id}"), &access, None).await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let repo = body(&r);
    assert_eq!(repo["full_name"], "alice/ci");
    assert_eq!(repo["permissions"]["admin"], true);
    assert_eq!(repo["default_branch"], "main");
    assert!(repo["clone_url"].as_str().unwrap().ends_with("/alice/ci.git"));

    // `Activate`: the hook Woodpecker creates, then the listing it uses to find it again.
    let hook = json!({"type": "gitea", "active": true,
        "events": ["push", "create", "pull_request", "release"],
        "config": {"url": "http://woodpecker.example.org/api/hook?access_token=x", "secret": "s3cr3t",
                   "content_type": "json"}});
    let r = api("POST", "/repos/alice/ci/hooks", &access, Some(hook)).await;
    assert_eq!(r.status(), 201, "{}", r.text());
    let hook_id = body(&r)["id"].as_i64().unwrap();
    assert!(!r.text().contains("s3cr3t"), "the secret is never shown");
    let r = api("GET", "/repos/alice/ci/hooks?page=1&limit=50", &access, None).await;
    assert_eq!(body(&r).as_array().unwrap().len(), 1);
    // The deploy keys it removes before cloning, and the version probe that decides about deploy tokens.
    let r = api("GET", "/repos/alice/ci/keys?page=1&limit=50", &access, None).await;
    assert_eq!(r.status(), 200);

    // `File`, `Dir`: the pipeline file at the commit of the push, and the directory form.
    let r = api(
        "GET",
        &format!("/repos/alice/ci/raw/.woodpecker.yaml?ref={sha}"),
        &access,
        None,
    )
    .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    assert_eq!(r.text(), PIPELINE);
    let r = api(
        "GET",
        &format!("/repos/alice/ci/contents/.woodpecker?ref={sha}"),
        &access,
        None,
    )
    .await;
    assert_eq!(r.status(), 404);
    // `Branches`, `BranchHead`, `PullRequests`.
    let r = api("GET", "/repos/alice/ci/branches?page=1&limit=50", &access, None).await;
    assert_eq!(body(&r)[0]["name"], "main");
    let r = api("GET", "/repos/alice/ci/branches/main", &access, None).await;
    assert_eq!(body(&r)["commit"]["id"], sha);
    let r = api(
        "GET",
        "/repos/alice/ci/pulls?state=open&page=1&limit=50",
        &access,
        None,
    )
    .await;
    assert_eq!(r.status(), 200);
    // `OrgMembership`, `Org`.
    let r = api("GET", "/orgs/acme/members/alice", &access, None).await;
    assert_eq!(r.status(), 204);
    let r = api("GET", "/users/alice/orgs/acme/permissions", &access, None).await;
    assert_eq!(body(&r)["is_owner"], true);
    let r = api("GET", "/orgs/acme", &access, None).await;
    assert_eq!(body(&r)["name"], "acme");

    // `Status`: pending, then success, as the combined state shows.
    for (state, expect) in [("pending", "pending"), ("success", "success")] {
        let r = api(
            "POST",
            &format!("/repos/alice/ci/statuses/{sha}"),
            &access,
            Some(
                json!({"state": state, "target_url": "http://127.0.0.1:8000/repos/1/pipeline/1",
                "description": "Pipeline is running", "context": "ci/woodpecker/push/woodpecker"}),
            ),
        )
        .await;
        assert_eq!(r.status(), 201, "{}", r.text());
        let r = api(
            "GET",
            &format!("/repos/alice/ci/commits/{sha}/status"),
            &access,
            None,
        )
        .await;
        assert_eq!(body(&r)["state"], expect);
    }

    // `Refresh`: the stored refresh token buys a new access token, with the client secret in the body.
    let r = anonymous
        .post_form(
            "/login/oauth/access_token",
            &[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh.as_str()),
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
            ],
        )
        .await;
    assert_eq!(r.status(), 200, "{}", r.text());
    let renewed = body(&r)["access_token"].as_str().unwrap().to_owned();
    let r = api("GET", "/user", &renewed, None).await;
    assert_eq!(r.status(), 200);

    // `Deactivate`.
    let r = api(
        "DELETE",
        &format!("/repos/alice/ci/hooks/{hook_id}"),
        &renewed,
        None,
    )
    .await;
    assert_eq!(r.status(), 204);

    // The grant is what the user approved: it cannot touch what the default scope leaves out.
    let r = api(
        "POST",
        "/user/keys",
        &renewed,
        Some(json!({"title": "x", "key": "ssh-ed25519 AAAA"})),
    )
    .await;
    assert_eq!(r.status(), 403, "{}", r.text());
    // A second use of the code fails and revokes what it made.
    let r = anonymous
        .post_form(
            "/login/oauth/access_token",
            &[
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", REDIRECT),
                ("client_id", client_id.as_str()),
                ("client_secret", secret.as_str()),
            ],
        )
        .await;
    assert_eq!(r.status(), 400);

    let r = api("GET", "/user", &renewed, None).await;
    assert_eq!(r.status(), 401, "a replayed code revokes the grant");
    w.server.shutdown().await;
}

/// A public client still needs PKCE and a scope; only a confidential client may leave them out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_public_client_still_needs_pkce_and_a_scope() {
    let w = World::start().await;
    let ctx = w.server.services().clone();
    let created = oauth::create_application(
        &ctx,
        &Actor::System,
        CreateApplication {
            owner: Some(ApplicationOwner::Instance),
            name: "Public".to_owned(),
            redirect_uris: vec![REDIRECT.to_owned()],
            confidential: false,
        },
    )
    .await
    .unwrap();
    let browser = w.server.client();
    browser
        .submit_form(
            "/user/login",
            "/user/login",
            &[("login", "alice"), ("password", PASSWORD)],
        )
        .await
        .assert_status(303);
    let path = format!(
        "/login/oauth/authorize?{}",
        serde_urlencoded::to_string([
            ("client_id", created.application.client_id.as_str()),
            ("redirect_uri", REDIRECT),
            ("response_type", "code"),
            ("state", "x"),
        ])
        .unwrap()
    );
    let response = browser.get(&path).await;
    response.assert_status(303);
    let location = response.location().unwrap();
    assert!(location.starts_with(REDIRECT), "{location}");
    assert_eq!(param(location, "error").as_deref(), Some("invalid_request"));
    w.server.shutdown().await;
}
